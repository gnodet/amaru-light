//! The host ports handed out to bots, kept in `<state>/ports` as
//! `<bot> <port>` lines so that each bot keeps its address. The file is
//! shared with the shell version of amaru-bot.

use anyhow::{Context, Result, bail};
use std::net::{IpAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The web port inside every bot container.
pub const CONTAINER_PORT: u16 = 8765;
/// Wanaku's Admin UI inside every bot container, published next to the web
/// page (on the same address) at the web port plus `wanaku_port_offset`.
pub const WANAKU_PORT: u16 = 8080;

pub struct Ports {
    dir: PathBuf,
    file: PathBuf,
}

/// Held while the ports file changes; released on drop.
pub struct Lock {
    dir: PathBuf,
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.dir);
    }
}

impl Ports {
    pub fn new(state: &Path) -> Self {
        Self {
            dir: state.to_path_buf(),
            file: state.join("ports"),
        }
    }

    pub fn path(&self) -> &Path {
        &self.file
    }

    /// Takes the lock directory, waiting up to five seconds for it.
    #[expect(
        clippy::disallowed_methods,
        reason = "a short CLI wait, with no async runtime"
    )]
    pub fn lock(&self) -> Result<Lock> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("cannot create {}", self.dir.display()))?;
        let dir = self.dir.join("lock");
        for _ in 0..50 {
            if std::fs::create_dir(&dir).is_ok() {
                return Ok(Lock { dir });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        bail!(
            "{} is held; remove it if no other amaru-bot is running",
            dir.display()
        )
    }

    /// Every `(bot, port)` recorded.
    pub fn entries(&self) -> Vec<(String, u16)> {
        let text = std::fs::read_to_string(&self.file).unwrap_or_default();
        text.lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                let bot = words.next()?;
                let port = words.next()?.parse().ok()?;
                Some((bot.to_string(), port))
            })
            .collect()
    }

    pub fn port_of(&self, bot: &str) -> Option<u16> {
        self.entries()
            .into_iter()
            .find_map(|(b, p)| (b == bot).then_some(p))
    }

    pub fn owner_of(&self, port: u16) -> Option<String> {
        self.entries()
            .into_iter()
            .find_map(|(b, p)| (p == port).then_some(b))
    }

    /// Records the bot's port, replacing any earlier one. Call with the lock.
    pub fn record(&self, bot: &str, port: u16) -> Result<()> {
        let mut entries: Vec<_> = self
            .entries()
            .into_iter()
            .filter(|(b, _)| b != bot)
            .collect();
        entries.push((bot.to_string(), port));
        self.write(entries)
    }

    /// Releases the bot's port. Call with the lock.
    pub fn forget(&self, bot: &str) -> Result<()> {
        let entries = self
            .entries()
            .into_iter()
            .filter(|(b, _)| b != bot)
            .collect();
        self.write(entries)
    }

    fn write(&self, mut entries: Vec<(String, u16)>) -> Result<()> {
        entries.sort();
        let text: String = entries.iter().map(|(b, p)| format!("{b} {p}\n")).collect();
        let tmp = self.dir.join(format!("ports.tmp.{}", std::process::id()));
        std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
        std::fs::rename(&tmp, &self.file)
            .with_context(|| format!("cannot write {}", self.file.display()))
    }

    /// The host port for `bot`: `wanted` when given, else the one it had,
    /// else the first port from `first` that no bot has and nothing uses.
    /// Call with the lock.
    pub fn pick(&self, bot: &str, wanted: Option<u16>, first: u16, bind: &str) -> Result<u16> {
        if let Some(port) = wanted {
            if let Some(owner) = self.owner_of(port).filter(|o| o != bot) {
                bail!("port {port} belongs to {owner} (run: amaru-bot forget {owner})");
            }
            if busy(bind, port) {
                bail!("port {port} is in use on this host");
            }
            return Ok(port);
        }
        if let Some(port) = self.port_of(bot) {
            if busy(bind, port) {
                bail!("port {port} of {bot} is in use on this host; pick another with --port");
            }
            return Ok(port);
        }
        (first..=u16::MAX)
            .find(|&p| p != CONTAINER_PORT && self.owner_of(p).is_none() && !busy(bind, p))
            .with_context(|| format!("no free port from {first}"))
    }
}

/// Whether something on this host already listens on the port. Other
/// errors (an address not on this host, a privileged port) are left for the
/// runtime to report.
///
/// On macOS (BSD sockets) a wildcard bind succeeds even while another
/// program listens on the loopback address with the same port, so for a
/// wildcard `bind` the loopback address is checked too.
pub fn busy(bind: &str, port: u16) -> bool {
    let in_use = |addr: &str| {
        TcpListener::bind((addr, port)).is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)
    };
    let loopback = match bind.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) if ip.is_unspecified() => Some("127.0.0.1"),
        Ok(IpAddr::V6(ip)) if ip.is_unspecified() => Some("::1"),
        _ => None,
    };
    in_use(bind) || loopback.is_some_and(in_use)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_held_on_loopback_is_busy_for_every_address() {
        let held = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        assert!(busy("127.0.0.1", port));
        assert!(busy("0.0.0.0", port));
    }
}
