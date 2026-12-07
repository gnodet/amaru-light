//! The API token: from `AMARU_WEB_TOKEN`, or made up at the first start.
//!
//! A daemon that listens beyond this machine without a token would let
//! anyone who reaches the port set it up, store secrets and run commands.
//! So when no token is given and the address is not a loopback one, the
//! daemon makes one, keeps it in the state directory, readable by its user
//! only, and prints it once.

use crate::scheduler::log;
use anyhow::{Context, Result};
use std::{io::Read, net::SocketAddr, os::unix::fs::PermissionsExt, path::Path};

/// The file in the state directory that keeps a made-up token.
pub const TOKEN_FILE: &str = "web-token";

/// The token the API requires, if any.
pub fn choose(state: &Path, addr: &SocketAddr, given: Option<String>) -> Result<Option<String>> {
    if given.is_some() || addr.ip().is_loopback() {
        return Ok(given);
    }
    let path = state.join(TOKEN_FILE);
    if let Ok(kept) = std::fs::read_to_string(&path)
        && !kept.trim().is_empty()
    {
        log(&format!("web: the API token is in {}", path.display()));
        return Ok(Some(kept.trim().to_owned()));
    }
    let token = fresh()?;
    std::fs::create_dir_all(state)?;
    std::fs::write(&path, &token).with_context(|| format!("cannot write {}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    log(&format!(
        "web: the API token is {token}; enter it on the web page. It is kept in {}",
        path.display()
    ));
    Ok(Some(token))
}

/// 32 random bytes, as hex.
fn fresh() -> Result<String> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .context("cannot read /dev/urandom")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_one_token_beyond_this_machine() {
        let dir = tempfile::tempdir().unwrap();
        let local: SocketAddr = "127.0.0.1:8765".parse().unwrap();
        let open: SocketAddr = "0.0.0.0:8765".parse().unwrap();
        assert_eq!(choose(dir.path(), &local, None).unwrap(), None);
        let given = Some("mine".to_owned());
        assert_eq!(choose(dir.path(), &open, given.clone()).unwrap(), given);
        let made = choose(dir.path(), &open, None).unwrap().unwrap();
        assert_eq!(made.len(), 64);
        assert_eq!(choose(dir.path(), &open, None).unwrap(), Some(made));
        let mode = std::fs::metadata(dir.path().join(TOKEN_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);
    }
}
