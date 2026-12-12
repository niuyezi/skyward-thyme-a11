//! Files the recovery keeps on /metadata between starts beside its
//! settings: the screen lock and the Wi-Fi networks the user asked it to
//! remember. Ported from venti1112/skyward-hummer (commits 624c28b and
//! 6abb7df), adapted to this fork: /metadata is made writable the way
//! `settings.rs` does it, through `skyward_vab::metadata_writable`, as
//! this fork has no `mount::with_writable`.
//!
//! What is kept here is kept in plain text, root's alone: the folder is
//! 0700 and each file 0600, written whole beside its own name and moved
//! over it, so a start cut short leaves the old file or the new one,
//! never half of either. Nothing kept here is ever written to a log.

use anyhow::{ensure, Context, Result};
use skyward_block::mount;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub const METADATA: &str = "/metadata";
pub const FOLDER: &str = "/metadata/skyward";

/// Do `work` on /metadata, mounted read-only for the moment where it is
/// not mounted, as in fastboot, and taken away again after.
pub fn with_metadata<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    let at = Path::new(METADATA);
    if mount::is_mount_point(at)? {
        return work();
    }
    mount::mount_ro(&Path::new(skyward_block::BY_NAME).join("metadata"), at)?;
    let done = work();
    mount::umount(at)?;
    done
}

/// Do `work` with /metadata writable, and read-only again after however
/// it went, as writing the settings does. A /metadata that will not go
/// writable is an error the caller reports and carries on from: keeping
/// a password must never block decrypting or joining a network.
pub fn with_writable<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    with_metadata(|| {
        skyward_vab::metadata_writable(true)?;
        let done = work();
        let back = skyward_vab::metadata_writable(false);
        let done = done?;
        back?;
        Ok(done)
    })
}

/// The folder kept files live in, made root's alone. A folder that is a
/// link is refused: what is written through it would not be on
/// /metadata at all.
pub fn private_folder(folder: &Path) -> Result<()> {
    match fs::symlink_metadata(folder) {
        Ok(meta) => ensure!(
            meta.is_dir() && !meta.file_type().is_symlink(),
            "{} is not a folder of its own, so nothing is kept in it",
            folder.display()
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            fs::create_dir_all(folder).with_context(|| format!("make {}", folder.display()))?;
            let meta = fs::symlink_metadata(folder).with_context(|| format!("look at {}", folder.display()))?;
            ensure!(meta.is_dir() && !meta.file_type().is_symlink(), "{} is not a folder of its own", folder.display());
        }
        Err(e) => return Err(e).with_context(|| format!("look at {}", folder.display())),
    }
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).with_context(|| format!("close {}", folder.display()))
}

/// Write `bytes` as the whole of `folder/name`, root's alone: into
/// `name.new` beside it (made afresh, never through a link left there),
/// flushed, closed to root, then moved over the file and the folder
/// flushed, so the name always holds a whole file.
pub fn write_private(folder: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    private_folder(folder)?;
    let writing = folder.join(format!("{name}.new"));
    match fs::symlink_metadata(&writing) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
            ensure!(false, "{} is a folder, so nothing is written there", writing.display())
        }
        Ok(_) => fs::remove_file(&writing).with_context(|| format!("clear {}", writing.display()))?,
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("look at {}", writing.display())),
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&writing)
        .with_context(|| format!("make {}", writing.display()))?;
    file.write_all(bytes).with_context(|| format!("write {}", writing.display()))?;
    file.sync_all().with_context(|| format!("write {}", writing.display()))?;
    drop(file);
    fs::set_permissions(&writing, fs::Permissions::from_mode(0o600)).with_context(|| format!("close {}", writing.display()))?;
    let at = folder.join(name);
    fs::rename(&writing, &at).with_context(|| format!("move {} over {}", writing.display(), at.display()))?;
    File::open(folder).and_then(|folder| folder.sync_all()).with_context(|| format!("write {}", folder.display()))
}

/// Read `folder/name` whole, where it is there and is a file of its own:
/// a link is not followed, as what it points at is not what was kept.
pub fn read_private(folder: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    let at = folder.join(name);
    match fs::symlink_metadata(&at) {
        Ok(meta) => {
            ensure!(
                meta.is_file() && !meta.file_type().is_symlink(),
                "{} is not a file of its own, so it is not read",
                at.display()
            );
            if meta.permissions().mode() & 0o077 != 0 {
                let _ = skyward_sys::kmsg(&format!("{} is readable beyond root; it is kept in plain text", at.display()));
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("look at {}", at.display())),
    }
    fs::read(&at).map(Some).with_context(|| format!("read {}", at.display()))
}

/// Take `folder/name` away, where it is there, and flush the folder so
/// the removal reaches the disk. A link there is removed as a link,
/// never followed.
pub fn remove_private(folder: &Path, name: &str) -> Result<()> {
    let at = folder.join(name);
    match fs::remove_file(&at) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("remove {}", at.display())),
    }
    // The folder may be gone with the file's own start; where it is
    // there, the removal goes to the disk it was written to.
    match File::open(folder) {
        Ok(open) => open.sync_all().with_context(|| format!("write {}", folder.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("open {}", folder.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_kept_file_is_roots_alone_and_replaced_whole() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("skyward");
        write_private(&folder, "unlock", b"1234").unwrap();
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join("unlock")), 0o600);
        assert_eq!(read_private(&folder, "unlock").unwrap().as_deref(), Some(&b"1234"[..]));
        write_private(&folder, "unlock", b"9876").unwrap();
        assert_eq!(read_private(&folder, "unlock").unwrap().as_deref(), Some(&b"9876"[..]));
        assert!(!folder.join("unlock.new").exists(), "nothing half-written is left");
        remove_private(&folder, "unlock").unwrap();
        assert_eq!(read_private(&folder, "unlock").unwrap(), None);
        remove_private(&folder, "unlock").unwrap();
    }

    #[test]
    fn a_link_is_never_followed_for_what_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("skyward");
        fs::create_dir(&folder).unwrap();
        let outside = dir.path().join("outside");
        fs::write(&outside, b"theirs").unwrap();
        std::os::unix::fs::symlink(&outside, folder.join("unlock")).unwrap();
        assert!(read_private(&folder, "unlock").is_err(), "a link is not read through");
        // Writing replaces the link itself; what it pointed at is untouched.
        write_private(&folder, "unlock", b"1234").unwrap();
        assert_eq!(fs::read(&outside).unwrap(), b"theirs");
        assert!(!fs::symlink_metadata(folder.join("unlock")).unwrap().file_type().is_symlink());
        // A link left where a write goes first is cleared, not followed.
        std::os::unix::fs::symlink(&outside, folder.join("wifi.new")).unwrap();
        write_private(&folder, "wifi", b"home").unwrap();
        assert_eq!(fs::read(&outside).unwrap(), b"theirs");
        // And a folder that is a link holds nothing kept.
        let linked = dir.path().join("linked");
        std::os::unix::fs::symlink(dir.path(), &linked).unwrap();
        assert!(write_private(&linked, "unlock", b"1234").is_err());
    }
}
