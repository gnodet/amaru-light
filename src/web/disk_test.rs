//! The Disk page with remote hosts: `/api/worktrees` and its sizes, over a
//! real host client.

use super::router;
use crate::{
    cleanup::{self, Sweep},
    host::{
        Hub,
        protocol::Hello,
        remote_test::{connected, connected_at},
    },
    lifecycle::{QUICK_WAIT, Services},
    testing::Fake,
    ticket::Ticket,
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
    ticket.set_host(Some(host));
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

/// POST `body` to `path`, as the page does.
async fn post(app: &Router, path: &str, body: &Value) -> (StatusCode, Value) {
    let request = Request::post(path)
        .header("content-type", "application/json")
        .header(super::ACTION_HEADER, "1")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// A project that frees its build output with `rm -rf target`.
async fn cleaning() -> Fake {
    let extra = "workspace:\n  clean: {run: \"rm -rf target\", after: 1h}\n";
    Fake::with_project("", extra).await
}

/// Ticket `number` waiting for a review on `host`, in `worktree`, which has
/// build output.
async fn reviewed_on(fake: &Fake, number: u64, host: &str, worktree: &Path) -> Ticket {
    let mut ticket = on_host(fake, number, host, worktree).await;
    ticket.state = crate::ticket::State::AwaitingReview;
    fake.svc.store.save(&mut ticket).unwrap();
    std::fs::create_dir_all(worktree.join("target")).unwrap();
    std::fs::write(worktree.join("target/big"), vec![0u8; 8192]).unwrap();
    ticket
}

fn kinds(fake: &Fake, ticket: &Ticket) -> Vec<String> {
    let events = fake.svc.store.events(ticket.id, 0).unwrap();
    events.into_iter().map(|e| e.kind).collect()
}

#[tokio::test]
async fn a_hosts_worktree_has_its_build_output_freed_on_request() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, client) = connected(dir.path()).await;
    let fake = cleaning().await;
    let root = hub.root("mac").unwrap();
    let path = worktree_in(&root, "amaru-1-fix", 1024);
    let ticket = reviewed_on(&fake, 1, "mac", &path).await;
    let app = router(Arc::new(hosted(&fake, &hub)), None);

    let (status, body) = call(&app, "/api/worktrees").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let found = entries(&body, Some("mac"));
    assert_eq!(found[0]["build"]["cleanable"], true, "{body}");
    assert_eq!(found[0]["build"]["cleaned_at"], Value::Null, "{body}");

    let request = serde_json::json!({
        "build": true,
        "worktrees": [{ "host": "mac", "path": path }],
    });
    let (status, body) = post(&app, "/api/worktrees/clean", &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["freed"][0]["ticket"], ticket.id, "{body}");
    assert_eq!(body["freed"][0]["host"], "mac");
    assert_eq!(body["offline"], serde_json::json!([]));
    assert!(body["freed_bytes"].as_u64().unwrap() >= 8192, "{body}");
    assert!(path.join("big").exists() && !path.join("target").exists());
    assert!(path.join(".amaru/build-cleaned").exists());
    assert!(kinds(&fake, &ticket).contains(&cleanup::BUILD_CLEANED.to_owned()));

    let (_, body) = call(&app, "/api/worktrees").await;
    let found = entries(&body, Some("mac"));
    assert_eq!(found[0]["build"]["cleanable"], false, "{body}");
    assert!(found[0]["build"]["cleaned_at"].is_string(), "{body}");
    client.abort();
}

#[tokio::test]
async fn a_request_frees_exactly_the_worktrees_it_lists() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, client) = connected(dir.path()).await;
    let fake = cleaning().await;
    let root = hub.root("mac").unwrap();
    let listed = worktree_in(&root, "amaru-1-fix", 16);
    let unlisted = worktree_in(&root, "amaru-2-fix", 16);
    reviewed_on(&fake, 1, "mac", &listed).await;
    reviewed_on(&fake, 2, "mac", &unlisted).await;
    let app = router(Arc::new(hosted(&fake, &hub)), None);

    let request = serde_json::json!({
        "build": true,
        "worktrees": [{ "host": "mac", "path": listed }],
    });
    let (status, body) = post(&app, "/api/worktrees/clean", &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["freed"].as_array().unwrap().len(), 1, "{body}");
    assert!(!listed.join("target").exists());
    assert!(unlisted.join("target/big").exists());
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

/// A ticket waiting for review on the daemon's machine, with build output,
/// and one on the host `away`, which stopped polling: the tickets and their
/// worktrees.
async fn reviewed_here_and_away(fake: &Fake) -> (Ticket, PathBuf, Ticket, PathBuf) {
    let local = fake.drive(fake.claim(1).await).await;
    let here = local.worktree.clone().unwrap();
    std::fs::create_dir_all(here.join("target")).unwrap();
    let there = PathBuf::from("/nowhere/repos/me/app/worktrees/amaru-2-fix");
    let mut ticket = on_host(fake, 2, "away", &there).await;
    ticket.state = crate::ticket::State::AwaitingReview;
    fake.svc.store.save(&mut ticket).unwrap();
    (local, here, ticket, there)
}

#[tokio::test]
async fn an_offline_host_is_reported_and_the_server_is_still_freed() {
    let fake = cleaning().await;
    let (local, here, ticket, there) = reviewed_here_and_away(&fake).await;
    let app = router(Arc::new(hosted(&fake, &away().await)), None);

    let request = serde_json::json!({
        "build": true,
        "worktrees": [{ "host": null, "path": here }, { "host": "away", "path": there }],
    });
    let started = std::time::Instant::now();
    let (status, body) = post(&app, "/api/worktrees/clean", &request).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["freed"][0]["ticket"], local.id, "{body}");
    assert_eq!(body["freed"][0]["host"], Value::Null);
    assert!(!here.join("target").exists());
    let offline = &body["offline"][0];
    assert_eq!(offline["host"], "away", "{body}");
    assert!(offline["error"].is_string());
    assert_eq!(offline["worktrees"][0], there.to_string_lossy().as_ref());
    let recorded = kinds(&fake, &ticket);
    assert!(
        !recorded.iter().any(|k| k.starts_with("BUILD_CLEAN")),
        "{recorded:?}"
    );

    // Without a list, every machine that is online: not the offline host.
    let all = serde_json::json!({ "build": true });
    let (status, body) = post(&app, "/api/worktrees/clean", &all).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["offline"], serde_json::json!([]), "{body}");
}

/// A ticket waiting for review on host `mac`, in a project whose clean
/// command waits while the worktree holds a `gate` file, which it does: the
/// services, the ticket and its worktree.
async fn gated_on_mac(hub: &Arc<Hub>) -> (Fake, Ticket, PathBuf) {
    let run = "while [ -e gate ]; do sleep 0.05; done; rm -rf target";
    let extra = format!("workspace:\n  clean: {{run: \"{run}\", after: 1h}}\n");
    let fake = Fake::with_project("", &extra).await;
    let path = worktree_in(&hub.root("mac").unwrap(), "amaru-1-fix", 16);
    let ticket = reviewed_on(&fake, 1, "mac", &path).await;
    std::fs::write(path.join("gate"), "").unwrap();
    (fake, ticket, path)
}

/// A request whose pass fails on the daemon's machine still waits for the
/// hosts' passes: answering at once would drop them, and a pass aborted in
/// its clean lets go of the ticket while the command goes on. Fails if the
/// request answers before the host's clean is done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failure_on_the_server_waits_for_the_hosts_clean() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (hub, client) = connected(dir.path()).await;
    let (fake, ticket, path) = gated_on_mac(&hub).await;
    // The server cannot list its worktrees: its pass fails.
    let here = fake.svc.workspace.root().to_path_buf();
    std::fs::create_dir_all(&here).unwrap();
    std::fs::set_permissions(&here, std::fs::Permissions::from_mode(0o000)).unwrap();
    let app = router(Arc::new(hosted(&fake, &hub)), None);

    let all = serde_json::json!({ "build": true });
    let request = tokio::spawn(async move { post(&app, "/api/worktrees/clean", &all).await });
    let claimed = || crate::scheduler::lock(&fake.svc.cleaning).contains(&ticket.id);
    while !claimed() && !request.is_finished() {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let early = request.is_finished();
    std::fs::remove_file(path.join("gate")).unwrap();
    let (status, body) = request.await.unwrap();
    std::fs::set_permissions(&here, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        !early,
        "the request answered during the host's clean: {body}"
    );
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(!claimed());
    assert!(!path.join("target").exists() && path.join(".amaru/build-cleaned").exists());
    assert!(kinds(&fake, &ticket).contains(&cleanup::BUILD_CLEANED.to_owned()));
    client.abort();
}
