//! A command that an operator started and follows: its output as it comes, a
//! line of input, and a way to stop it. Signing an agent CLI in is one.

use crate::process;
use anyhow::{Context, Result};
use std::{
    collections::BTreeMap,
    fmt,
    ops::Range,
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, Command},
    sync::Notify,
};

/// Output kept of each command, from the end.
const MAX_OUTPUT: usize = 32 * 1024;
/// A command still running after this long is stopped.
const TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// How long to read on after the command ended: a process it left behind may
/// hold the pipes open.
const DRAIN: Duration = Duration::from_secs(2);

/// How a command ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Finished,
    Code(i32),
    Signal,
    Stopped,
    TimedOut,
    /// Nobody can say, for this reason.
    Lost(String),
}

impl From<ExitStatus> for End {
    fn from(status: ExitStatus) -> Self {
        match status.code() {
            Some(0) => Self::Finished,
            Some(code) => Self::Code(code),
            None => Self::Signal,
        }
    }
}

impl fmt::Display for End {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Finished => f.write_str("finished"),
            Self::Code(code) => write!(f, "failed with exit code {code}"),
            Self::Signal => f.write_str("ended by a signal"),
            Self::Stopped => f.write_str("stopped"),
            Self::TimedOut => f.write_str("timed out"),
            Self::Lost(why) => write!(f, "failed: {why}"),
        }
    }
}

/// What to tell someone who follows a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum News {
    Output,
    Ended,
}

/// Who to tell.
pub type Tell = Box<dyn Fn(News) + Send + Sync>;

/// Work to do after a command has finished well, given its output to add to.
/// What it returns, when not empty, is added to how the command ended. A stop
/// drops it where it is; the time limit is only for the command.
pub type Then =
    Box<dyn FnOnce(Arc<Terminal>) -> std::pin::Pin<Box<dyn Future<Output = String> + Send>> + Send>;

/// A command as it is now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub output: String,
    /// How it ended, once it has, with what its [`Then`] said.
    pub end: Option<(End, String)>,
    pub started_at: String,
}

#[derive(Debug)]
struct Progress {
    output: Vec<u8>,
    /// Whether the front of the output is gone.
    cut: bool,
    end: Option<(End, String)>,
    started_at: String,
    /// Masked wherever the command shows one.
    secrets: Vec<String>,
}

impl Progress {
    /// Where the secrets are in `text`, in order. Those that overlap are one.
    fn hidden(&self, text: &str) -> Vec<Range<usize>> {
        let mut found: Vec<_> = self.secrets.iter().flat_map(|s| all(text, s)).collect();
        found.sort_unstable_by_key(|one| one.start);
        let mut merged: Vec<Range<usize>> = Vec::new();
        for one in found {
            match merged.last_mut() {
                Some(last) if one.start < last.end => last.end = last.end.max(one.end),
                _ => merged.push(one),
            }
        }
        merged
    }

    fn hide(&self, text: &str) -> String {
        let mut shown = String::new();
        let mut at = 0;
        for secret in self.hidden(text) {
            shown.push_str(&text[at..secret.start]);
            shown.push_str("[key hidden]");
            at = secret.end;
        }
        shown + &text[at..]
    }

    /// The last part of the output, without the secrets and without a part of
    /// one.
    fn shown(&self) -> String {
        let text = clean(&String::from_utf8_lossy(&self.output));
        let (mut from, mut to) = (0, text.len());
        if self.cut {
            // It can begin with the rest of a secret.
            let longest = self.secrets.first().map_or(0, String::len);
            from = text.ceil_char_boundary(longest);
        }
        if self.end.is_none() {
            // The rest of a secret can still come.
            let begun = self.secrets.iter().map(|secret| begun(&text, secret));
            to -= begun.max().unwrap_or_default();
        }
        // Never inside a secret that is there whole.
        for secret in self.hidden(&text) {
            for at in [&mut from, &mut to] {
                if secret.start < *at && *at < secret.end {
                    *at = secret.end;
                }
            }
        }
        let shown = text.get(from..to).unwrap_or_default();
        // Longer than before, when the secrets are short.
        process::tail(&self.hide(shown), MAX_OUTPUT)
    }
}

/// Every place of `secret` in `text`, also those that overlap.
fn all(text: &str, secret: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = text.get(from..).and_then(|rest| rest.find(secret)) {
        let start = from + at;
        found.push(start..start + secret.len());
        from = text.ceil_char_boundary(start + 1);
    }
    found
}

/// How many bytes at the end of `text` are the first part of `secret`.
fn begun(text: &str, secret: &str) -> usize {
    let is_begun = |at: &usize| {
        let part = secret.get(..*at);
        part.is_some_and(|part| text.ends_with(part))
    };
    (1..secret.len()).rev().find(is_begun).unwrap_or_default()
}

/// A command that runs, or ran.
pub struct Terminal {
    progress: Mutex<Progress>,
    tell: Option<Tell>,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    stop: Notify,
}

impl fmt::Debug for Terminal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Terminal").finish_non_exhaustive()
    }
}

impl Terminal {
    /// Run `command`, and once it has finished well, `then` before anyone sees
    /// it end.
    pub fn start(
        command: &mut Command,
        then: Option<Then>,
        tell: Option<Tell>,
    ) -> Result<Arc<Self>> {
        // Not the `Debug` of the command, which shows its variables, and with
        // them the secrets.
        let program = command.as_std().get_program().display().to_string();
        let child = command
            .spawn()
            .with_context(|| format!("cannot run {program}"))?;
        Ok(watch(child, then, tell))
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        crate::lock(&self.progress)
    }

    fn tell(&self, news: News) {
        if let Some(tell) = &self.tell {
            tell(news);
        }
    }

    pub fn append(&self, bytes: &[u8]) {
        {
            let mut p = self.progress();
            p.output.extend_from_slice(bytes);
            if p.output.len() > MAX_OUTPUT {
                let cut = p.output.len() - MAX_OUTPUT;
                p.output.drain(..cut);
                p.cut = true;
            }
        }
        self.tell(News::Output);
    }

    pub fn view(&self) -> View {
        let p = self.progress();
        View {
            output: p.shown(),
            end: p.end.clone().map(|(end, note)| (end, p.hide(&note))),
            started_at: p.started_at.clone(),
        }
    }

    /// Mask each of `secrets` in the output, also in what is there already. Of
    /// one with several lines, such as a private key, also each long line.
    pub fn hide<'a>(&self, secrets: impl IntoIterator<Item = &'a str>) {
        let mut progress = self.progress();
        let hidden = &mut progress.secrets;
        for secret in secrets.into_iter().map(str::trim) {
            let lines = secret.lines().map(str::trim).filter(|line| line.len() >= 8);
            hidden.extend(lines.chain([secret]).map(ToOwned::to_owned));
        }
        hidden.retain(|secret| !secret.is_empty());
        // One can be a part of another.
        hidden.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    }

    /// Whether the command can get a line now.
    pub fn takes_input(&self) -> bool {
        // Someone writes to it when it is locked.
        self.stdin.try_lock().is_ok_and(|stdin| stdin.is_some())
    }

    /// Send one line, such as a pasted code.
    pub async fn input(&self, text: &str) -> Result<()> {
        let mut stdin = self.stdin.lock().await;
        let pipe = stdin.as_mut().context("the command takes no input")?;
        let line = format!("{}\n", text.trim_end_matches(['\r', '\n']));
        pipe.write_all(line.as_bytes()).await?;
        pipe.flush().await?;
        Ok(())
    }

    /// Send a secret, which no output shows, and end the input.
    pub async fn secret(&self, secret: &str) -> Result<()> {
        self.hide([secret]);
        let pipe = self.stdin.lock().await.take();
        let mut pipe = pipe.context("the command takes no input")?;
        let line = format!("{}\n", secret.trim());
        pipe.write_all(line.as_bytes())
            .await
            .context("cannot pass the secret to the command")?;
        pipe.shutdown().await.ok();
        Ok(())
    }

    /// Stop the command, or the work that follows it.
    pub fn stop(&self) {
        self.stop.notify_one();
    }
}

/// A command for [`Terminal::start`]: its output piped, in its own process
/// group.
pub fn program(program: &str, args: &[String], env: &BTreeMap<String, String>) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .envs(process::child_env())
        .envs(env)
        .env("NO_COLOR", "1")
        .env_remove("AMARU_HOST_TOKEN")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    cmd
}

/// Collect the child's output and wait for it to end, be stopped or time out.
fn watch(mut child: Child, then: Option<Then>, tell: Option<Tell>) -> Arc<Terminal> {
    let terminal = Arc::new(Terminal {
        tell,
        progress: Mutex::new(Progress {
            output: Vec::new(),
            cut: false,
            end: None,
            started_at: crate::now(),
            secrets: Vec::new(),
        }),
        stdin: tokio::sync::Mutex::new(child.stdin.take()),
        stop: Notify::new(),
    });
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let readers = [
        stdout.map(|o| tokio::spawn(collect(o, Arc::clone(&terminal)))),
        stderr.map(|e| tokio::spawn(collect(e, Arc::clone(&terminal)))),
    ];
    tokio::spawn(finish(child, Arc::clone(&terminal), readers, then));
    terminal
}

type Reader = Option<tokio::task::JoinHandle<()>>;

/// Record how the command ended once its output is read.
async fn finish(
    mut child: Child,
    terminal: Arc<Terminal>,
    readers: [Reader; 2],
    then: Option<Then>,
) {
    let end = wait(&mut child, &terminal).await;
    for reader in readers.into_iter().flatten() {
        let abort = reader.abort_handle();
        if tokio::time::timeout(DRAIN, reader).await.is_err() {
            abort.abort();
        }
    }
    *terminal.stdin.lock().await = None;
    let ended = match then.filter(|_| end == End::Finished) {
        Some(then) => tokio::select! {
            // A stop may be waiting already. Work that is done at once, such as
            // the record of a sign-in that went well, is not lost to it.
            biased;
            note = then(Arc::clone(&terminal)) => (end, note),
            () = terminal.stop.notified() => (End::Stopped, String::new()),
        },
        None => (end, String::new()),
    };
    terminal.progress().end = Some(ended);
    terminal.tell(News::Ended);
}

/// Wait for the child to end, be stopped or time out, and say which.
async fn wait(child: &mut Child, terminal: &Terminal) -> End {
    let stopped = tokio::select! {
        status = child.wait() => {
            return status.map_or_else(|e| End::Lost(e.to_string()), End::from);
        }
        () = terminal.stop.notified() => End::Stopped,
        () = tokio::time::sleep(TIMEOUT) => End::TimedOut,
    };
    process::kill_group(child);
    let _ = child.kill().await;
    stopped
}

async fn collect(mut from: impl AsyncRead + Unpin, terminal: Arc<Terminal>) {
    let mut buf = [0u8; 4096];
    while let Ok(n) = from.read(&mut buf).await {
        if n == 0 {
            break;
        }
        terminal.append(&buf[..n]);
    }
}

/// Drop terminal escape sequences and carriage returns.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => skip_escape(&mut chars),
            '\r' if chars.peek() != Some(&'\n') => out.push('\n'),
            '\r' => {}
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.next() {
        // CSI: parameters, then one final byte from @ to ~.
        Some('[') => {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
        // OSC, such as a hyperlink: up to BEL or ESC \.
        Some(']') => {
            while let Some(c) = chars.next() {
                if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                    break;
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests;
