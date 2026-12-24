//! How much room a disk has.

use crate::process;
use std::{path::Path, time::Duration};

/// The size and the free space, in bytes, of the file system that `place` is
/// on, or would be made on. `None` when `df` cannot tell.
pub async fn space(place: &Path) -> Option<(u64, u64)> {
    let place = std::path::absolute(place).ok()?;
    let folder = place.ancestors().find(|folder| folder.is_dir())?;
    // By its path and not from inside: the folder of a container engine can be
    // one that this user may not enter.
    let line = ["-Pk", "--", folder.to_str()?];
    let out = process::capture("df", &line, Path::new("/"), Duration::from_secs(10))
        .await
        .ok()?;
    read(&out)
}

/// Read what `df -Pk` says of one place, here or on a remote host.
pub fn read(out: &str) -> Option<(u64, u64)> {
    // Filesystem 1024-blocks Used Available Capacity Mounted-on
    let fields: Vec<&str> = out.lines().nth(1)?.split_whitespace().collect();
    let size: u64 = fields.get(1)?.parse().ok()?;
    let free: u64 = fields.get(3)?.parse().ok()?;
    Some((size * 1024, free * 1024))
}

/// Bytes as a short human-readable size.
pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    #[allow(clippy::cast_precision_loss)]
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prints_sizes() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(1536), "1.5 KB");
        assert_eq!(human(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn reads_what_df_says() {
        let out = "Filesystem 1024-blocks Used Available Capacity Mounted on\n\
                   /dev/sda1 1000 400 600 40% /home\n";
        assert_eq!(read(out), Some((1000 * 1024, 600 * 1024)));
        assert_eq!(read("df: cannot"), None);
    }

    /// Such as `/var/lib/docker` for a user of the `docker` group.
    #[tokio::test]
    async fn a_folder_that_this_user_may_not_enter_has_a_disk() {
        use std::{fs, os::unix::fs::PermissionsExt as _};
        let dir = tempfile::tempdir().unwrap();
        let closed = dir.path().join("closed");
        fs::create_dir(&closed).unwrap();
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(space(&closed).await.is_some());
    }

    #[tokio::test]
    async fn a_folder_that_is_not_there_is_on_the_disk_of_the_one_above() {
        let dir = tempfile::tempdir().unwrap();
        let (size, free) = space(&dir.path().join("a/b")).await.unwrap();
        assert!(size > 0 && free <= size);
    }
}
