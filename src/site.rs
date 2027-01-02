//! Where work runs: the daemon's own machine or a remote host.

use crate::process::{self, Cancel, Exit, Line, Output, Spec};
use anyhow::{Context, Result};
use async_trait::async_trait;
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    time::Duration,
};

/// Abstracts where a ticket's processes and file access run: locally on the
/// daemon's machine, or on a remote host over the polling protocol.
///
/// Most methods use `#[async_trait]`; `run_watched` is desugared by hand
/// because its `&mut dyn FnMut` callback needs an explicit lifetime that
/// `async_trait` cannot express.
#[async_trait]
pub trait Site: Send + Sync + std::fmt::Debug {
    /// Run a process, as [`process::run_watched`]. Desugared manually so
    /// that `on_line` borrows from the caller, not from a boxed future.
    fn run_watched<'a>(
        &'a self,
        spec: &'a Spec,
        cancel: Option<Cancel>,
        on_line: &'a mut (dyn FnMut(&str) -> Line + Send),
    ) -> Pin<Box<dyn Future<Output = Result<Output>> + Send + 'a>>;

    async fn exists(&self, path: &Path) -> Result<bool>;
    async fn read(&self, path: &Path) -> Result<Option<Vec<u8>>>;
    async fn write(&self, path: &Path, data: &[u8], mode: u32) -> Result<()>;
    async fn remove(&self, path: &Path) -> Result<()>;
    async fn make_dir(&self, path: &Path) -> Result<()>;
    async fn replace_dir(&self, dir: &Path, files: Vec<(String, Vec<u8>)>) -> Result<()>;
    async fn subdirs(&self, dir: &Path) -> Result<Vec<PathBuf>>;

    /// The host's name; `None` for the daemon's own machine.
    fn host(&self) -> Option<&str> {
        None
    }
}

/// The daemon's own machine: processes with [`process::run_watched`], files
/// with [`tokio::fs`].
#[derive(Clone, Debug, Default)]
pub struct LocalSite;

#[async_trait]
impl Site for LocalSite {
    fn run_watched<'a>(
        &'a self,
        spec: &'a Spec,
        cancel: Option<Cancel>,
        on_line: &'a mut (dyn FnMut(&str) -> Line + Send),
    ) -> Pin<Box<dyn Future<Output = Result<Output>> + Send + 'a>> {
        Box::pin(process::run_watched(spec, cancel, on_line))
    }

    async fn exists(&self, path: &Path) -> Result<bool> {
        Ok(tokio::fs::try_exists(path).await?)
    }

    async fn read(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        match tokio::fs::read(path).await {
            Ok(data) => Ok(Some(data)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    async fn write(&self, path: &Path, data: &[u8], mode: u32) -> Result<()> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(path, data).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).await?;
        }
        let _ = mode;
        Ok(())
    }

    async fn remove(&self, path: &Path) -> Result<()> {
        match tokio::fs::metadata(path).await {
            Ok(meta) if meta.is_dir() => {
                tokio::fs::remove_dir_all(path).await?;
            }
            Ok(_) => {
                tokio::fs::remove_file(path).await?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    async fn make_dir(&self, path: &Path) -> Result<()> {
        Ok(tokio::fs::create_dir_all(path).await?)
    }

    async fn replace_dir(&self, dir: &Path, files: Vec<(String, Vec<u8>)>) -> Result<()> {
        if tokio::fs::try_exists(dir).await.unwrap_or(false) {
            tokio::fs::remove_dir_all(dir).await?;
        }
        tokio::fs::create_dir_all(dir).await?;
        for (name, data) in files {
            let path = dir.join(name);
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            tokio::fs::write(&path, data).await?;
        }
        Ok(())
    }

    async fn subdirs(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let mut result = Vec::new();
        let mut entries = match tokio::fs::read_dir(dir).await {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(result),
            Err(e) => {
                return Err(e).with_context(|| format!("cannot list {}", dir.display()));
            }
        };
        while let Some(entry) = entries.next_entry().await? {
            // A symbolic link is never followed: only real directories count.
            let ft = entry.file_type().await?;
            if ft.is_dir() {
                result.push(entry.path());
            }
        }
        Ok(result)
    }
}

/// A site whose host is gone: every call fails with [`HostGone`]. Used by the
/// maintain path so it can still read the pull request from GitHub (through the
/// forge) while the host-side operations fail gracefully.
#[derive(Clone, Debug)]
pub struct GoneSite(pub String);

#[async_trait]
impl Site for GoneSite {
    fn run_watched<'a>(
        &'a self,
        _spec: &'a Spec,
        _cancel: Option<Cancel>,
        _on_line: &'a mut (dyn FnMut(&str) -> Line + Send),
    ) -> Pin<Box<dyn Future<Output = Result<Output>> + Send + 'a>> {
        let err = HostGone(self.0.clone());
        Box::pin(async move { Err(err.into()) })
    }

    async fn exists(&self, _path: &Path) -> Result<bool> {
        Err(HostGone(self.0.clone()).into())
    }

    async fn read(&self, _path: &Path) -> Result<Option<Vec<u8>>> {
        Err(HostGone(self.0.clone()).into())
    }

    async fn write(&self, _path: &Path, _data: &[u8], _mode: u32) -> Result<()> {
        Err(HostGone(self.0.clone()).into())
    }

    async fn remove(&self, _path: &Path) -> Result<()> {
        Err(HostGone(self.0.clone()).into())
    }

    async fn make_dir(&self, _path: &Path) -> Result<()> {
        Err(HostGone(self.0.clone()).into())
    }

    async fn replace_dir(&self, _dir: &Path, _files: Vec<(String, Vec<u8>)>) -> Result<()> {
        Err(HostGone(self.0.clone()).into())
    }

    async fn subdirs(&self, _dir: &Path) -> Result<Vec<PathBuf>> {
        Err(HostGone(self.0.clone()).into())
    }

    fn host(&self) -> Option<&str> {
        Some(&self.0)
    }
}

/// The host went offline or was lost during a call. Never the ticket's fault.
#[derive(Debug)]
pub struct HostGone(pub String);

impl std::fmt::Display for HostGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "host gone: {}", self.0)
    }
}

impl std::error::Error for HostGone {}

/// Run a process and return its stdout, like [`process::capture`] but
/// through a [`Site`].
pub async fn capture(
    site: &dyn Site,
    program: &str,
    args: &[&str],
    cwd: &Path,
    timeout: Duration,
) -> Result<String> {
    let spec = Spec {
        program: program.into(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        cwd: cwd.to_path_buf(),
        timeout,
        ..Spec::default()
    };
    capture_spec(site, &spec).await
}

/// Run `spec` and return its stdout, like [`process::capture_spec`] but
/// through a [`Site`].
pub async fn capture_spec(site: &dyn Site, spec: &Spec) -> Result<String> {
    let mut text = String::new();
    let output = site
        .run_watched(spec, None, &mut |line| {
            text.push_str(line);
            text.push('\n');
            Line::Progress
        })
        .await?;
    if !output.success() {
        anyhow::bail!(
            "{} {} failed ({:?}): {}",
            spec.program,
            spec.args.join(" "),
            output.exit,
            output.stderr.trim(),
        );
    }
    Ok(text)
}

/// Run a shell command through a [`Site`], with the same behaviour as
/// [`process::shell`]: stderr is merged into stdout with `exec 2>&1`,
/// and the output is limited to the last [`process::STDERR_TAIL`] bytes.
pub async fn shell(
    site: &dyn Site,
    command: &str,
    cwd: PathBuf,
    timeout: Duration,
    cancel: Option<Cancel>,
) -> Result<(Exit, String)> {
    let spec = Spec {
        program: "sh".into(),
        args: vec!["-c".into(), format!("exec 2>&1; {command}")],
        cwd,
        timeout,
        ..Spec::default()
    };
    let mut text = String::new();
    let output = site
        .run_watched(&spec, cancel, &mut |line| {
            text.push_str(line);
            text.push('\n');
            Line::Progress
        })
        .await?;
    Ok((output.exit, process::tail(&text, process::STDERR_TAIL)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn local_site_runs_a_process() {
        let site = LocalSite;
        let out = capture(
            &site,
            "echo",
            &["hello"],
            Path::new("/tmp"),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(out.trim(), "hello");
    }

    #[tokio::test]
    async fn capture_error_includes_the_arguments() {
        let site = LocalSite;
        let err = capture(
            &site,
            "false",
            &["--flag", "value"],
            Path::new("/tmp"),
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("false --flag value failed"), "got: {msg}");
    }

    #[tokio::test]
    async fn local_site_file_operations() {
        let site = LocalSite;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.txt");

        assert!(!site.exists(&file).await.unwrap());
        assert!(site.read(&file).await.unwrap().is_none());

        site.write(&file, b"hello", 0o644).await.unwrap();
        assert!(site.exists(&file).await.unwrap());
        assert_eq!(site.read(&file).await.unwrap().unwrap(), b"hello");

        site.remove(&file).await.unwrap();
        assert!(!site.exists(&file).await.unwrap());

        // remove a missing path is fine
        site.remove(&file).await.unwrap();
    }

    #[tokio::test]
    async fn local_site_directory_operations() {
        let site = LocalSite;
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");

        site.make_dir(&sub).await.unwrap();
        assert!(site.exists(&sub).await.unwrap());

        let nested = sub.join("a");
        site.make_dir(&nested).await.unwrap();
        let dirs = site.subdirs(&sub).await.unwrap();
        assert_eq!(dirs, vec![nested.clone()]);

        // subdirs of a missing dir
        let missing = dir.path().join("nope");
        assert!(site.subdirs(&missing).await.unwrap().is_empty());

        site.remove(&sub).await.unwrap();
        assert!(!site.exists(&sub).await.unwrap());
    }

    #[tokio::test]
    async fn local_site_replace_dir() {
        let site = LocalSite;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("ctx");

        let files = vec![
            ("a.txt".into(), b"aaa".to_vec()),
            ("sub/b.txt".into(), b"bbb".to_vec()),
        ];
        site.replace_dir(&target, files).await.unwrap();
        assert_eq!(
            site.read(&target.join("a.txt")).await.unwrap().unwrap(),
            b"aaa"
        );
        assert_eq!(
            site.read(&target.join("sub/b.txt")).await.unwrap().unwrap(),
            b"bbb"
        );

        // replace wipes old content
        let files = vec![("c.txt".into(), b"ccc".to_vec())];
        site.replace_dir(&target, files).await.unwrap();
        assert!(site.read(&target.join("a.txt")).await.unwrap().is_none());
        assert_eq!(
            site.read(&target.join("c.txt")).await.unwrap().unwrap(),
            b"ccc"
        );
    }
}
