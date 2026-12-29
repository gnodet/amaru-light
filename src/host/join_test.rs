//! Integration test: a real client connects to a real hub over loopback.

#[cfg(test)]
mod tests {
    use crate::{
        host::{
            Hub,
            client::{Config, Host, Tuning},
            hub::CallEvent,
            protocol::{Answer, Op, RunOp},
        },
        live::Live,
        process::Exit,
        testing::Fake,
        web::live_router_with,
    };
    use anyhow::Result;
    use std::{path::PathBuf, sync::Arc, time::Duration};

    const TOKEN: &str = "test-token-for-join";

    fn fast_tuning() -> Tuning {
        Tuning {
            poll_timeout: Duration::from_millis(500),
            call_timeout: Duration::from_secs(5),
            retry_min: Duration::from_millis(10),
            retry_max: Duration::from_millis(50),
            conflict_wait: Duration::from_millis(20),
        }
    }

    fn run_op(program: &str, args: &[&str], timeout_ms: u64) -> Op {
        Op::Run(Box::new(RunOp {
            program: program.into(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            env: Default::default(),
            cwd: PathBuf::new(),
            stdin: None,
            without: Vec::new(),
            lossy: false,
            max_stdout: None,
            timeout_ms,
            idle_ms: None,
        }))
    }

    async fn server() -> (Arc<Hub>, axum::Router) {
        let fake = Fake::new("").await;
        let hub = Hub::new();
        let mut svc = Arc::unwrap_or_clone(Arc::clone(&fake.svc));
        svc.hub = Some(Arc::clone(&hub));
        let router = live_router_with(Live::new(svc), None, Some(TOKEN.into()));
        (hub, router)
    }

    async fn client(dir: &std::path::Path, router: &axum::Router) -> Arc<Host> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let r = router.clone();
        tokio::spawn(async move { axum::serve(listener, r).await.unwrap() });
        let mut config = Config::new(&url, "mac", &dir.join("root"), TOKEN).unwrap();
        config.tuning = fast_tuning();
        Arc::new(Host::new(config).await.unwrap())
    }

    async fn start(
        dir: &std::path::Path,
    ) -> (Arc<Hub>, Arc<Host>, tokio::task::JoinHandle<Result<()>>) {
        let (hub, router) = server().await;
        let host = client(dir, &router).await;
        let serving = Arc::clone(&host);
        let handle = tokio::spawn(async move { Box::pin(serving.serve()).await });
        wait_online(&hub).await;
        (hub, host, handle)
    }

    async fn wait_online(hub: &Hub) {
        for _ in 0..200 {
            if hub.online("mac") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(hub.online("mac"), "host did not connect");
    }

    fn exited(event: &CallEvent) -> Option<Exit> {
        match event {
            CallEvent::Done(Ok(Answer::Exited { exit, .. })) => Some(*exit),
            _ => None,
        }
    }

    async fn collect(call: &mut crate::host::hub::CallHandle) -> (Vec<String>, CallEvent) {
        let mut lines = Vec::new();
        loop {
            match call.next().await {
                CallEvent::Lines(batch) => lines.extend(batch),
                done => return (lines, done),
            }
        }
    }

    #[tokio::test]
    async fn run_a_command_and_get_its_lines_and_exit() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, _host, handle) = start(dir.path()).await;
        let op = run_op("sh", &["-c", "echo hello; echo world"], 5_000);
        let mut call = hub.start("mac", op).unwrap();
        let (lines, event) = collect(&mut call).await;
        assert_eq!(exited(&event), Some(Exit::Code(0)));
        assert!(lines.contains(&"hello".to_string()));
        assert!(lines.contains(&"world".to_string()));
        handle.abort();
    }

    #[tokio::test]
    async fn write_and_read_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, _host, handle) = start(dir.path()).await;
        let file = dir.path().join("root/test-file.txt");
        let data = base64_encode(b"hello from the hub");
        let write_op = Op::Write {
            path: file.clone(),
            data,
            mode: 0o644,
        };
        let mut wc = hub.start("mac", write_op).unwrap();
        assert!(matches!(wc.next().await, CallEvent::Done(Ok(Answer::Unit))));
        let mut rc = hub.start("mac", Op::Read { path: file }).unwrap();
        let event = rc.next().await;
        assert!(matches!(
            &event,
            CallEvent::Done(Ok(Answer::Data(Some(d))))
                if base64_decode(d) == b"hello from the hub"
        ));
        handle.abort();
    }

    async fn read_pid(file: &std::path::Path) -> i32 {
        for _ in 0..200 {
            if let Ok(text) = std::fs::read_to_string(file)
                && let Ok(pid) = text.trim().parse()
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        std::fs::read_to_string(file)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    async fn assert_dead(pid: i32) {
        for _ in 0..100 {
            if nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err(),
            "process {pid} still alive"
        );
    }

    #[tokio::test]
    async fn cancel_a_running_process() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("root/cancel-pid");
        let script = format!(
            "echo $$ > {f}.tmp; mv {f}.tmp {f}; sleep 60",
            f = pid_file.display()
        );
        let (hub, _host, handle) = start(dir.path()).await;
        let op = run_op("sh", &["-c", &script], 60_000);
        let mut call = hub.start("mac", op).unwrap();
        let pid = read_pid(&pid_file).await;
        call.cancel();
        let event = tokio::time::timeout(Duration::from_secs(10), call.next())
            .await
            .expect("cancel timed out");
        let ok = matches!(
            &event,
            CallEvent::Done(Ok(Answer::Exited { exit, .. }))
                if matches!(exit, Exit::Cancelled | Exit::Signal)
        ) || matches!(&event, CallEvent::Gone(_));
        assert!(ok, "expected cancel or gone, got {event:?}");
        assert_dead(pid).await;
        handle.abort();
    }

    #[tokio::test]
    async fn a_timeout_arrives_as_exit_timed_out() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, _host, handle) = start(dir.path()).await;
        let mut call = hub.start("mac", run_op("sleep", &["60"], 200)).unwrap();
        let (_, event) = collect(&mut call).await;
        assert_eq!(exited(&event), Some(Exit::TimedOut));
        handle.abort();
    }

    fn base64_encode(data: &[u8]) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(data)
    }

    fn base64_decode(text: &str) -> Vec<u8> {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD
            .decode(text)
            .unwrap()
    }
}
