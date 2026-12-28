//! The Disk page with remote hosts: `/api/worktrees` and its sizes, over a
//! real host client.

use super::router;
use crate::{
    cleanup::{self, Free, Idle, Sweep},
    host::{
        Hub,
        protocol::Hello,
        remote_test::{connected, connected_at},
    },
    lifecycle::{QUICK_WAIT, Services},
    testing::Fake,
    ticket::{State, Ticket},
    worktree::Workspace,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tower::ServiceExt;

async fn call(app: &Router, path: &str) -> (StatusCode, Value) {
    let request = Request::get(path).body(Body::empty()).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn size_of(path: &Path, host: Option<&str>) -> String {
    let path = encode(&path.to_string_lossy());
    match host {
        Some(host) => format!("/api/worktrees/size?path={path}&host={}", encode(host)),
        None => format!("/api/worktrees/size?path={path}"),
    }
}

/// The services of `fake` with `hub`.
fn hosted(fake: &Fake, hub: &Arc<Hub>) -> Services {
    let mut svc = Arc::unwrap_or_clone(Arc::clone(&fake.svc));
    svc.hub = Some(Arc::clone(hub));
    svc
}

/// A worktree directory under `root`'s workspace with `bytes` in a file.
fn worktree_in(root: &Path, name: &str, bytes: usize) -> PathBuf {
    let path = root.join("repos/me/app/worktrees").join(name);
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("big"), vec![1u8; bytes]).unwrap();
    path
}

fn entries<'a>(body: &'a Value, host: Option<&str>) -> Vec<&'a Value> {
    let worktrees = body["worktrees"].as_array().unwrap();
    (worktrees.iter())
        .filter(|w| w["host"].as_str() == host)
        .collect()
}

/// Ticket `number` of `fake`, on `host`, working in `worktree`.
async fn on_host(fake: &Fake, number: u64, host: &str, worktree: &Path) -> Ticket {
    let mut ticket = fake.claim(number).await;
    ticket.host = Some(host.to_owned());
    ticket.worktree = Some(worktree.to_path_buf());
    fake.svc.store.save(&mut ticket).unwrap();
    ticket
}

#[tokio::test]
async fn lists_an_online_hosts_worktrees_with_their_ticket_and_usage() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, client) = connected(dir.path()).await;
    let fake = Fake::new("").await;
    let root = hub.root("mac").unwrap();
    let path = worktree_in(&root, "amaru-1-fix", 4096);
    let ticket = on_host(&fake, 1, "mac", &path).await;
    let app = router(Arc::new(hosted(&fake, &hub)), None);

    let (status, body) = call(&app, "/api/worktrees").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let found = entries(&body, Some("mac"));
    assert_eq!(found.len(), 1, "{body}");
    assert_eq!(found[0]["path"], path.to_string_lossy().as_ref());
    assert_eq!(found[0]["ticket"], ticket.id);
    assert_eq!(found[0]["usage"], "active");
    assert_eq!(body["hosts"][0]["name"], "mac");
    assert_eq!(body["hosts"][0]["available"], true);
    assert!(body["hosts"][0]["disk"]["free_bytes"].as_u64().unwrap() > 0);
    // The server has no worktree of its own: the host's ticket is not it.
    assert!(entries(&body, None).is_empty());

    let (status, body) = call(&app, &size_of(&path, Some("mac"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["host"], "mac");
    assert!(body["bytes"].as_u64().unwrap() >= 4096, "{body}");
    client.abort();
}

/// A hub that knows the host `away`, which stopped polling.
async fn away() -> Arc<Hub> {
    let hub = Hub::new();
    let hello = Hello {
        protocol: 1,
        name: "away".into(),
        instance: "i1".into(),
        root: "/nowhere".into(),
        platform: "test".into(),
        version: "0".into(),
    };
    hub.hello(hello).unwrap();
    // The host stops polling.
    tokio::time::pause();
    tokio::time::advance(crate::host::hub::ONLINE).await;
    tokio::time::resume();
    assert!(!hub.online("away"));
    hub
}

#[tokio::test]
async fn an_offline_host_is_reported_and_the_servers_worktrees_still_come() {
    let fake = Fake::new("").await;
    let local = fake.drive(fake.claim(1).await).await;
    let hub = away().await;
    let app = router(Arc::new(hosted(&fake, &hub)), None);

    let started = std::time::Instant::now();
    let (status, body) = call(&app, "/api/worktrees").await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(status, StatusCode::OK, "{body}");
    let server = entries(&body, None);
    assert_eq!(server.len(), 1, "{body}");
    assert_eq!(server[0]["ticket"], local.id);
    assert_eq!(body["hosts"][0]["name"], "away");
    assert_eq!(body["hosts"][0]["available"], false);
    assert_eq!(body["hosts"][0]["disk"], Value::Null);
    assert!(body["hosts"][0]["error"].is_string());
    assert!(body["disk"]["free_bytes"].as_u64().is_some());

    // Its sizes are unknown, not 0.
    let path = PathBuf::from("/nowhere/repos/me/app/worktrees/x");
    let (status, _) = call(&app, &size_of(&path, Some("away"))).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn the_same_path_on_two_machines_gives_two_entries_each_with_its_size() {
    let dir = tempfile::tempdir().unwrap();
    // The server and the host work in the same directory, so that both
    // list the same path.
    let root = dir.path().canonicalize().unwrap();
    let (hub, client) = connected_at(&root).await;
    let fake = Fake::new("").await;
    let path = worktree_in(&root, "amaru-7-same", 4096);
    // A sparse file: the server adds up file lengths, while `du` on the host
    // counts the blocks the files take, so the two sizes differ.
    let sparse = std::fs::File::create(path.join("sparse")).unwrap();
    sparse.set_len(64 << 20).unwrap();
    let mut svc = hosted(&fake, &hub);
    svc.workspace = Workspace::new(&root);
    let app = router(Arc::new(svc), None);

    let (_, body) = call(&app, "/api/worktrees").await;
    let (server, host) = (entries(&body, None), entries(&body, Some("mac")));
    assert_eq!((server.len(), host.len()), (1, 1), "{body}");
    assert_eq!(server[0]["path"], host[0]["path"]);

    let (status, here) = call(&app, &size_of(&path, None)).await;
    assert_eq!(status, StatusCode::OK, "{here}");
    let (status, there) = call(&app, &size_of(&path, Some("mac"))).await;
    assert_eq!(status, StatusCode::OK, "{there}");
    let (here, there) = (
        here["bytes"].as_u64().unwrap(),
        there["bytes"].as_u64().unwrap(),
    );
    assert!(here >= (64 << 20) + 4096, "server: {here}");
    assert!((4096..64 << 20).contains(&there), "host: {there}");
    client.abort();
}

#[tokio::test]
async fn a_path_outside_the_listed_worktrees_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, client) = connected(dir.path()).await;
    let fake = Fake::new("").await;
    let root = hub.root("mac").unwrap();
    let listed = worktree_in(&root, "amaru-1-fix", 16);
    let app = router(Arc::new(hosted(&fake, &hub)), None);
    for host in [None, Some("mac")] {
        let (status, _) = call(&app, &size_of(Path::new("/etc"), host)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{host:?}");
    }
    // The parent of a worktree on the host is not one.
    let parent = listed.parent().unwrap();
    let (status, _) = call(&app, &size_of(parent, Some("mac"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // A host's worktree is not the server's.
    let (status, _) = call(&app, &size_of(&listed, None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    client.abort();
}

#[tokio::test]
async fn sweeping_a_host_measures_what_it_deletes_or_says_it_cannot() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (hub, client) = connected(dir.path()).await;
    let fake = Fake::new("").await;
    let root = hub.root("mac").unwrap();
    let measured = worktree_in(&root, "amaru-1-left", 4096);
    let unreadable = worktree_in(&root, "amaru-2-left", 16);
    let locked = unreadable.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("f"), b"x").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let svc = Arc::new(hosted(&fake, &hub))
        .on_host("mac", QUICK_WAIT)
        .unwrap();

    let dry = Sweep {
        dry_run: true,
        ..Sweep::default()
    };
    let swept = cleanup::sweep(&svc, &dry).await;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    let swept = swept.unwrap();
    let bytes = |path: &Path| swept.iter().find(|r| r.path == path).unwrap().bytes;
    assert!(bytes(&measured).is_some_and(|b| b >= 4096));
    // A `du` that cannot read everything gives no size, never 0.
    assert_eq!(bytes(&unreadable), None);
    assert_eq!(cleanup::human_opt(bytes(&unreadable)), "size unknown");
    client.abort();
}

#[tokio::test]
async fn a_worktree_listed_as_left_over_is_one_the_sweep_deletes() {
    let dir = tempfile::tempdir().unwrap();
    // The daemon and the host share a root: a ticket on the host uses the
    // path, so it is in use on the host and left over on the daemon's machine.
    let root = dir.path().canonicalize().unwrap();
    let (hub, client) = connected_at(&root).await;
    let fake = Fake::new("").await;
    let path = worktree_in(&root, "amaru-1-fix", 16);
    on_host(&fake, 1, "mac", &path).await;
    let mut svc = hosted(&fake, &hub);
    svc.workspace = Workspace::new(&root);
    let svc = Arc::new(svc);
    let app = router(Arc::clone(&svc), None);

    let (_, body) = call(&app, "/api/worktrees").await;
    assert_eq!(entries(&body, None)[0]["usage"], "leftover", "{body}");
    assert_eq!(entries(&body, Some("mac"))[0]["usage"], "active", "{body}");
    let dry = Sweep {
        dry_run: true,
        ..Sweep::default()
    };
    let here = cleanup::sweep(&svc, &dry).await.unwrap();
    assert_eq!(here.iter().map(|r| &r.path).collect::<Vec<_>>(), [&path]);
    let on = svc.on_host("mac", QUICK_WAIT).unwrap();
    assert!(cleanup::sweep(&on, &dry).await.unwrap().is_empty());
    client.abort();
}

/// Build output is freed on the daemon's machine only: a host's worktree
/// shows none, and is not freed, even when the same path exists here.
#[tokio::test]
async fn a_hosts_build_output_is_neither_shown_nor_freed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (hub, client) = connected_at(&root).await;
    let fake = Fake::new("workspace: {clean: {run: rm big}}\n").await;
    let path = worktree_in(&root, "amaru-1-fix", 4096);
    std::fs::create_dir(path.join(".amaru")).unwrap();
    std::fs::write(path.join(".amaru/build-cleaned"), crate::db::now()).unwrap();
    let mut ticket = on_host(&fake, 1, "mac", &path).await;
    ticket.state = State::AwaitingReview;
    fake.svc.store.save(&mut ticket).unwrap();
    let mut svc = hosted(&fake, &hub);
    svc.workspace = Workspace::new(&root);
    let svc = Arc::new(svc);

    let (_, body) = call(&router(Arc::clone(&svc), None), "/api/worktrees").await;
    let found = entries(&body, Some("mac"));
    assert_eq!(found[0]["ticket"], ticket.id, "{body}");
    assert_eq!(found[0]["build"], Value::Null, "{body}");
    let now = Free {
        idle: Idle::Ignore,
        ..Free::default()
    };
    assert!(cleanup::free_build(&svc, &now).await.unwrap().is_empty());
    assert!(path.join("big").exists());
    client.abort();
}
