//! A [`Site`] on a remote host: every process and file access is a call
//! sent through the [`Hub`].

use super::{
    Hub,
    hub::{CallEvent, CallHandle},
    protocol::{Answer, DirFile, Op, RunOp},
};
use crate::{
    process::{Cancel, Exit, Line, Output, Spec},
    site::{HostGone, Site},
};
use anyhow::{Result, bail};
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    time::Duration,
};
use tokio::time::{Instant, timeout, timeout_at};

/// How long a cancelled call may take to report that it ended. After that
/// the host counts as lost: a process that may still run is not forgotten.
pub const CANCEL_WAIT: Duration = Duration::from_secs(15);

/// A host, as a place to run processes and keep files.
///
/// `timeout` limits how long file operations and, for the main loop's short
/// wait, process calls may take. The hub's LOST rule (ten minutes without a
/// poll) is the last resort for a job's long-running process calls; a site
/// made with the short wait (30 s) limits those too, so that a sleeping
/// laptop never holds up the other tickets.
#[derive(Clone, Debug)]
pub struct RemoteSite {
    hub: std::sync::Arc<Hub>,
    host: String,
    timeout: Duration,
}

fn gone(host: &str, why: impl std::fmt::Display) -> anyhow::Error {
    HostGone(format!("{host}: {why}")).into()
}

fn encode(data: &[u8]) -> String {
    STANDARD.encode(data)
}

fn run_op(spec: &Spec) -> Op {
    let millis = u64::try_from(spec.timeout.as_millis()).unwrap_or(u64::MAX);
    let idle_ms = spec
        .idle
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    Op::Run(Box::new(RunOp {
        program: spec.program.clone(),
        args: spec.args.clone(),
        env: spec.env.clone(),
        cwd: spec.cwd.clone(),
        stdin: spec.stdin.clone(),
        timeout_ms: millis,
        idle_ms,
        without: spec.without.clone(),
        lossy: spec.lossy,
        max_stdout: spec.max_stdout,
    }))
}

/// Resolves when `cancel` turns true; never when it is `None` or closed.
async fn cancelled(cancel: &mut Option<Cancel>) {
    if let Some(cancel) = cancel
        && cancel.wait_for(|stop| *stop).await.is_ok()
    {
        return;
    }
    std::future::pending::<()>().await;
}

impl RemoteSite {
    pub fn new(hub: std::sync::Arc<Hub>, host: &str, timeout: Duration) -> Self {
        Self {
            hub,
            host: host.to_owned(),
            timeout,
        }
    }

    async fn run(
        &self,
        spec: &Spec,
        cancel: Option<Cancel>,
        on_line: &mut (dyn FnMut(&str) -> Line + Send),
    ) -> Result<Output> {
        let call = self.hub.start(&self.host, run_op(spec))?;
        if self.timeout <= crate::lifecycle::QUICK_WAIT {
            self.run_short(call, cancel, on_line).await
        } else {
            self.run_long(call, cancel, on_line).await
        }
    }

    async fn run_short(
        &self,
        mut call: CallHandle,
        mut cancel: Option<Cancel>,
        on_line: &mut (dyn FnMut(&str) -> Line + Send),
    ) -> Result<Output> {
        let deadline = Instant::now() + self.timeout;
        loop {
            tokio::select! {
                event = call.next() => match event {
                    CallEvent::Lines(l) => l.iter().for_each(|s| _ = on_line(s)),
                    CallEvent::Done(r) => return self.finished(r),
                    CallEvent::Gone(w) => return Err(gone(&self.host, w)),
                },
                () = cancelled(&mut cancel) => return self.stop(call, on_line).await,
                () = tokio::time::sleep_until(deadline) => {
                    call.cancel();
                    return Err(gone(&self.host, "no answer"));
                }
            }
        }
    }

    async fn run_long(
        &self,
        mut call: CallHandle,
        mut cancel: Option<Cancel>,
        on_line: &mut (dyn FnMut(&str) -> Line + Send),
    ) -> Result<Output> {
        loop {
            tokio::select! {
                event = call.next() => match event {
                    CallEvent::Lines(l) => l.iter().for_each(|s| _ = on_line(s)),
                    CallEvent::Done(r) => return self.finished(r),
                    CallEvent::Gone(w) => return Err(gone(&self.host, w)),
                },
                () = cancelled(&mut cancel) => return self.stop(call, on_line).await,
            }
        }
    }

    /// The end of a call nobody cancelled.
    fn finished(&self, result: Result<Answer, String>) -> Result<Output> {
        match result {
            Ok(Answer::Exited {
                exit: Exit::Cancelled,
                ..
            }) => Err(gone(&self.host, "the host is stopping")),
            Ok(Answer::Exited { exit, stderr }) => Ok(Output { exit, stderr }),
            Ok(other) => bail!("unexpected answer from {}: {other:?}", self.host),
            Err(message) => bail!("{}: {message}", self.host),
        }
    }

    /// Ask the host to stop the call and wait for it to say it did. Dropping
    /// the handle instead would forget the call, and a restarted agent could
    /// then share the worktree with the old one.
    async fn stop(
        &self,
        mut call: CallHandle,
        on_line: &mut (dyn FnMut(&str) -> Line + Send),
    ) -> Result<Output> {
        call.request_cancel();
        let end = Instant::now() + CANCEL_WAIT;
        loop {
            match timeout_at(end, call.next()).await {
                Ok(CallEvent::Lines(lines)) => lines.iter().for_each(|line| _ = on_line(line)),
                Ok(CallEvent::Done(Ok(Answer::Exited { exit, stderr }))) => {
                    return Ok(Output { exit, stderr });
                }
                Ok(CallEvent::Done(Ok(other))) => bail!("unexpected answer: {other:?}"),
                Ok(CallEvent::Done(Err(message))) => bail!("{}: {message}", self.host),
                Ok(CallEvent::Gone(why)) => return Err(gone(&self.host, why)),
                Err(_) => {
                    call.cancel();
                    return Err(gone(&self.host, "the cancelled call did not end"));
                }
            }
        }
    }

    /// A call that is not a process: its answer, or `HostGone`.
    async fn ask(&self, op: Op) -> Result<Answer> {
        let mut call = self.hub.start(&self.host, op)?;
        loop {
            match timeout(self.timeout, call.next()).await {
                Ok(CallEvent::Lines(_)) => {}
                Ok(CallEvent::Done(Ok(answer))) => return Ok(answer),
                Ok(CallEvent::Done(Err(message))) => bail!("{}: {message}", self.host),
                Ok(CallEvent::Gone(why)) => return Err(gone(&self.host, why)),
                Err(_) => return Err(gone(&self.host, "no answer")),
            }
        }
    }

    async fn ask_unit(&self, op: Op) -> Result<()> {
        match self.ask(op).await? {
            Answer::Unit => Ok(()),
            other => bail!("unexpected answer from {}: {other:?}", self.host),
        }
    }
}

#[async_trait]
impl Site for RemoteSite {
    fn run_watched<'a>(
        &'a self,
        spec: &'a Spec,
        cancel: Option<Cancel>,
        on_line: &'a mut (dyn FnMut(&str) -> Line + Send),
    ) -> Pin<Box<dyn Future<Output = Result<Output>> + Send + 'a>> {
        Box::pin(self.run(spec, cancel, on_line))
    }

    async fn exists(&self, path: &Path) -> Result<bool> {
        match self.ask(Op::Exists { path: path.into() }).await? {
            Answer::Exists(found) => Ok(found),
            other => bail!("unexpected answer from {}: {other:?}", self.host),
        }
    }

    async fn read(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        match self.ask(Op::Read { path: path.into() }).await? {
            Answer::Data(None) => Ok(None),
            Answer::Data(Some(text)) => Ok(Some(STANDARD.decode(text)?)),
            other => bail!("unexpected answer from {}: {other:?}", self.host),
        }
    }

    async fn write(&self, path: &Path, data: &[u8], mode: u32) -> Result<()> {
        let path = path.into();
        let data = encode(data);
        self.ask_unit(Op::Write { path, data, mode }).await
    }

    async fn remove(&self, path: &Path) -> Result<()> {
        self.ask_unit(Op::Remove { path: path.into() }).await
    }

    async fn make_dir(&self, path: &Path) -> Result<()> {
        self.ask_unit(Op::MakeDir { path: path.into() }).await
    }

    async fn replace_dir(&self, dir: &Path, files: Vec<(String, Vec<u8>)>) -> Result<()> {
        let files = (files.into_iter())
            .map(|(name, data)| DirFile {
                name,
                data: encode(&data),
            })
            .collect();
        let path = dir.into();
        self.ask_unit(Op::ReplaceDir { path, files }).await
    }

    async fn subdirs(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        match self.ask(Op::Subdirs { path: dir.into() }).await? {
            Answer::Paths(paths) => Ok(paths),
            other => bail!("unexpected answer from {}: {other:?}", self.host),
        }
    }

    fn host(&self) -> Option<&str> {
        Some(&self.host)
    }
}
