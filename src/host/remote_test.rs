//! Tests of `RemoteSite`: on a hub driven by hand, and over a real client.

use crate::{
    host::{
        Hub,
        client::{Config, Host, Tuning},
        protocol::{Answer, Done, Hello, Poll, PollAnswer},
        remote::RemoteSite,
    },
    live::Live,
    process::{Cancel, Exit, Output, Spec},
    site::{HostGone, Site},
    testing::Fake,
    web::live_router_with,
};
use anyhow::Result;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::watch;

const TOKEN: &str = "test-token-for-remote-site";

/// A host `mac` working in `dir/root`, connected to a hub over loopback by a
/// real client. Abort the handle to stop it.
pub(crate) async fn connected(dir: &Path) -> (Arc<Hub>, tokio::task::JoinHandle<Result<()>>) {
    connected_at(&dir.join("root")).await
}

/// Like [`connected`], with the host working in `root`.
pub(crate) async fn connected_at(root: &Path) -> (Arc<Hub>, tokio::task::JoinHandle<Result<()>>) {
    let fake = Fake::new("").await;
    let hub = Hub::new();
    let mut svc = Arc::unwrap_or_clone(Arc::clone(&fake.svc));
    svc.hub = Some(Arc::clone(&hub));
    let router = live_router_with(Live::new(svc), None, Some(TOKEN.into()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut config = Config::new(&url, "mac", root, TOKEN).unwrap();
    config.tuning = Tuning {
        poll_timeout: Duration::from_millis(500),
        call_timeout: Duration::from_secs(30),
        retry_min: Duration::from_millis(10),
        retry_max: Duration::from_millis(50),
        conflict_wait: Duration::from_millis(20),
    };
    let host = Arc::new(Host::new(config).await.unwrap());
    let handle = tokio::spawn(async move { Box::pin(host.serve()).await });
    for _ in 0..200 {
        if hub.online("mac") {
            return (hub, handle);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(hub.online("mac"), "host did not connect");
    (hub, handle)
}

/// A site for `mac`.
pub(crate) fn site(hub: &Arc<Hub>) -> RemoteSite {
    RemoteSite::new(Arc::clone(hub), "mac", Duration::from_secs(60))
}

fn hello(hub: &Hub) -> String {
    let hello = Hello {
        protocol: 1,
        name: "mac".into(),
        instance: "i1".into(),
        root: "/root".into(),
        platform: "test".into(),
        version: "0".into(),
    };
    hub.hello(hello).unwrap().session
}

async fn poll(hub: &Hub, session: &str, running: &[String]) -> PollAnswer {
    let poll = Poll {
        session: session.into(),
        running: running.to_vec(),
    };
    hub.poll(poll, Duration::ZERO).await.unwrap()
}

fn spec() -> Spec {
    Spec {
        program: "true".into(),
        timeout: Duration::from_secs(5),
        ..Spec::default()
    }
}

fn exited(exit: Exit, session: &str, call: &str) -> Done {
    Done {
        session: session.into(),
        call: call.into(),
        result: Ok(Answer::Exited {
            exit,
            stderr: "e".into(),
        }),
    }
}

async fn run(site: &RemoteSite, cancel: Option<Cancel>) -> Result<Output> {
    site.run_watched(&spec(), cancel, &mut |_| crate::process::Line::Progress)
        .await
}

fn is_gone(error: &anyhow::Error) -> bool {
    error.downcast_ref::<HostGone>().is_some()
}

#[tokio::test]
async fn a_host_the_hub_does_not_know_fails_every_operation() {
    let site = RemoteSite::new(Hub::new(), "nobody", Duration::from_secs(1));
    let path = Path::new("/x");
    assert!(is_gone(&run(&site, None).await.unwrap_err()));
    assert!(is_gone(&site.exists(path).await.unwrap_err()));
    assert!(is_gone(&site.read(path).await.unwrap_err()));
    assert!(is_gone(&site.write(path, b"", 0o600).await.unwrap_err()));
    assert!(is_gone(&site.remove(path).await.unwrap_err()));
    assert!(is_gone(&site.make_dir(path).await.unwrap_err()));
    assert!(is_gone(&site.replace_dir(path, vec![]).await.unwrap_err()));
    assert!(is_gone(&site.subdirs(path).await.unwrap_err()));
    assert_eq!(site.host(), Some("nobody"));
}

#[tokio::test(start_paused = true)]
async fn a_host_that_stops_polling_is_gone() {
    let hub = Hub::new();
    let session = hello(&hub);
    let site = RemoteSite::new(Arc::clone(&hub), "mac", Duration::from_secs(3600));
    let running = tokio::spawn(async move { run(&site, None).await });
    // The host takes the call and then never polls again.
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(poll(&hub, &session, &[]).await.calls.len(), 1);
    let error = running.await.unwrap().unwrap_err();
    assert!(is_gone(&error), "{error:#}");
}

#[tokio::test(start_paused = true)]
async fn a_silent_file_op_is_gone_after_the_timeout() {
    let hub = Hub::new();
    let _session = hello(&hub);
    let site = RemoteSite::new(Arc::clone(&hub), "mac", Duration::from_secs(30));
    let error = site.exists(Path::new("/x")).await.unwrap_err();
    assert!(is_gone(&error), "{error:#}");
}

#[tokio::test(start_paused = true)]
async fn a_quiet_process_is_not_gone_while_the_host_polls() {
    let hub = Hub::new();
    let session = hello(&hub);
    let site = RemoteSite::new(Arc::clone(&hub), "mac", Duration::from_secs(600));
    let hub2 = Arc::clone(&hub);
    let session2 = session.clone();
    let running = tokio::spawn(async move { run(&site, None).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    let id = poll(&hub, &session, &[]).await.calls[0].id.clone();
    // The host keeps polling but the process prints nothing for 11 minutes.
    for _ in 0..22 {
        tokio::time::advance(Duration::from_secs(30)).await;
        poll(&hub2, &session2, std::slice::from_ref(&id)).await;
    }
    // The call is still alive: finish it.
    hub.done(exited(Exit::Code(0), &session, &id)).unwrap();
    let output = running.await.unwrap().unwrap();
    assert!(output.success());
}

#[tokio::test(start_paused = true)]
async fn a_cancel_nobody_asked_for_means_the_host_is_stopping() {
    let hub = Hub::new();
    let session = hello(&hub);
    let site = RemoteSite::new(Arc::clone(&hub), "mac", Duration::from_secs(60));
    let running = tokio::spawn(async move { run(&site, None).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    let id = poll(&hub, &session, &[]).await.calls[0].id.clone();
    hub.done(exited(Exit::Cancelled, &session, &id)).unwrap();
    let error = running.await.unwrap().unwrap_err();
    assert!(is_gone(&error), "{error:#}");
}

#[tokio::test(start_paused = true)]
async fn a_cancel_waits_for_the_host_to_say_the_call_ended() {
    let hub = Hub::new();
    let session = hello(&hub);
    let site = RemoteSite::new(Arc::clone(&hub), "mac", Duration::from_secs(60));
    let (stop, cancel) = watch::channel(false);
    let running = tokio::spawn(async move { run(&site, Some(cancel)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    let id = poll(&hub, &session, &[]).await.calls[0].id.clone();
    stop.send_replace(true);
    tokio::time::sleep(Duration::from_secs(1)).await;
    // The host is told to stop, and the call is still tracked.
    let answer = poll(&hub, &session, std::slice::from_ref(&id)).await;
    assert_eq!(answer.cancel, vec![id.clone()]);
    assert!(!running.is_finished());
    // Ten seconds on, the process dies at last.
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(!running.is_finished());
    hub.done(exited(Exit::Cancelled, &session, &id)).unwrap();
    let output = running.await.unwrap().unwrap();
    assert_eq!(output.exit, Exit::Cancelled);
}

#[tokio::test(start_paused = true)]
async fn a_cancel_that_is_never_answered_gives_up_after_fifteen_seconds() {
    let hub = Hub::new();
    let session = hello(&hub);
    let site = RemoteSite::new(Arc::clone(&hub), "mac", Duration::from_secs(600));
    let (stop, cancel) = watch::channel(false);
    let started = tokio::time::Instant::now();
    let running = tokio::spawn(async move { run(&site, Some(cancel)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(poll(&hub, &session, &[]).await.calls.len(), 1);
    stop.send_replace(true);
    tokio::time::sleep(Duration::from_secs(14)).await;
    assert!(!running.is_finished(), "gave up before 15 seconds");
    let error = running.await.unwrap().unwrap_err();
    assert!(is_gone(&error), "{error:#}");
    assert!(started.elapsed() >= Duration::from_secs(15));
}

#[tokio::test]
async fn file_operations_go_through_the_hub() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, handle) = connected(dir.path()).await;
    let site = site(&hub);
    let root = hub.root("mac").unwrap();
    let file = root.join("a/b.txt");
    assert!(!site.exists(&file).await.unwrap());
    assert_eq!(site.read(&file).await.unwrap(), None);
    site.write(&file, b"hello", 0o644).await.unwrap();
    assert!(site.exists(&file).await.unwrap());
    assert_eq!(site.read(&file).await.unwrap().unwrap(), b"hello");
    site.make_dir(&root.join("c/d")).await.unwrap();
    let mut subdirs = site.subdirs(&root).await.unwrap();
    subdirs.sort();
    assert_eq!(subdirs, vec![root.join("a"), root.join("c")]);
    let files = vec![("x.txt".to_owned(), b"x".to_vec())];
    site.replace_dir(&root.join("c"), files).await.unwrap();
    assert_eq!(
        site.read(&root.join("c/x.txt")).await.unwrap().unwrap(),
        b"x"
    );
    assert!(!site.exists(&root.join("c/d")).await.unwrap());
    site.remove(&root.join("a")).await.unwrap();
    assert!(!site.exists(&file).await.unwrap());
    handle.abort();
}

#[tokio::test]
async fn a_process_streams_its_lines_and_its_exit() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, handle) = connected(dir.path()).await;
    let site = site(&hub);
    let spec = Spec {
        program: "sh".into(),
        args: vec![
            "-c".into(),
            "echo one; echo two; echo bad >&2; exit 3".into(),
        ],
        timeout: Duration::from_secs(10),
        ..Spec::default()
    };
    let mut seen = Vec::new();
    let output = site
        .run_watched(&spec, None, &mut |line| {
            seen.push(line.to_owned());
            crate::process::Line::Progress
        })
        .await
        .unwrap();
    assert_eq!(output.exit, Exit::Code(3));
    assert!(output.stderr.contains("bad"));
    assert_eq!(seen, ["one", "two"]);
    handle.abort();
}
