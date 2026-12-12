//! The bits, the owner and the label a module's files carry once they are
//! unpacked, as the installers of every solution give them: `set_perm` and
//! `set_perm_recursive` of Magisk's and KernelSU's installers, done here so
//! that a module is never left unlabelled by a script that forgot to.
//!
//! Ported from venti1112/skyward-hummer commit 3119c43.

use anyhow::{Context, Result};
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// The label of the files a module mounts over the system, and of the module
/// itself: what `u:object_r:system_file:s0` is to the kernel that reads it.
pub const SYSTEM: &str = "u:object_r:system_file:s0";
/// The label of what a module mounts over vendor.
pub const VENDOR: &str = "u:object_r:vendor_file:s0";

const LABEL: &[u8] = b"security.selinux\0";

/// Give every entry under `dir`, the folder itself too, `dirs` or `files` as
/// its bits, `owner` as its owner and group, and `label` as its SELinux
/// label, as `set_perm_recursive` gives them.
pub fn tree(dir: &Path, dirs: u32, files: u32, owner: (u32, u32), label: &str) -> Result<()> {
    // The folder itself is never a link to somewhere else: what is given
    // bits, an owner and a label is the module's own tree, and a link
    // inside it is labelled as a link and never walked through.
    anyhow::ensure!(
        fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()),
        "{} is no folder of its own",
        dir.display()
    );
    set(dir, dirs, owner, label)?;
    for entry in fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry.with_context(|| format!("read {}", dir.display()))?;
        let path = entry.path();
        let kind = entry.file_type().with_context(|| format!("look at {}", path.display()))?;
        if kind.is_dir() {
            tree(&path, dirs, files, owner, label)?;
        } else if kind.is_symlink() {
            // A link has no bits of its own to set: it carries the label the
            // kernel checks when it reads what the link points at.
            set_label(&path, label)?;
        } else {
            set(&path, files, owner, label)?;
        }
    }
    Ok(())
}

/// Give `path` `mode` and `label`, and `owner` while the recovery runs as
/// the one that may set it.
fn set(path: &Path, mode: u32, owner: (u32, u32), label: &str) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).with_context(|| format!("set the bits of {}", path.display()))?;
    // A process that is not root cannot give a file an owner, and a test on
    // a build machine is no such process; the phone's recovery always is.
    if unsafe { libc::geteuid() } == 0 {
        std::os::unix::fs::chown(path, Some(owner.0), Some(owner.1))
            .with_context(|| format!("give {} to {}:{}", path.display(), owner.0, owner.1))?;
    }
    set_label(path, label)
}

/// Store `label` as `path`'s SELinux label, a link's own and not what it
/// points at.
pub fn set_label(path: &Path, label: &str) -> Result<()> {
    let at = CString::new(path.as_os_str().as_bytes()).with_context(|| format!("{} holds a NUL", path.display()))?;
    let value = CString::new(label).context("a label holds a NUL")?;
    let set = unsafe { libc::lsetxattr(at.as_ptr(), LABEL.as_ptr().cast(), value.as_ptr().cast(), label.len(), 0) };
    if set == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    // Off the phone there is no label to set — the machine the tests run
    // on may refuse it outright — and nothing to tell. Every Android has
    // SELinux, so on the phone a label that will not be set is told, and
    // stops the install: a module the kernel cannot read is no module.
    // A flag file is the one exception, and its caller says so.
    if !cfg!(target_os = "android") || e.raw_os_error() == Some(libc::ENOTSUP) {
        return Ok(());
    }
    Err(e).with_context(|| format!("label {} {label}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_of_a_tree_takes_its_bits_and_its_label() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("module");
        fs::create_dir_all(root.join("system/bin")).unwrap();
        fs::write(root.join("module.prop"), b"id=zram\n").unwrap();
        fs::write(root.join("system/bin/tool"), b"tool").unwrap();
        tree(&root, 0o755, 0o644, (0, 0), SYSTEM).unwrap();
        let bits = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(bits(&root), 0o755);
        assert_eq!(bits(&root.join("system/bin")), 0o755);
        assert_eq!(bits(&root.join("module.prop")), 0o644);
        assert_eq!(bits(&root.join("system/bin/tool")), 0o644);
    }

    #[test]
    fn a_folder_that_holds_programs_gives_them_their_bits_too() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("module");
        fs::create_dir_all(root.join("system/bin")).unwrap();
        fs::write(root.join("system/bin/tool"), b"tool").unwrap();
        tree(&root.join("system/bin"), 0o755, 0o755, (0, 2000), SYSTEM).unwrap();
        assert_eq!(fs::metadata(root.join("system/bin/tool")).unwrap().permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn a_link_in_a_tree_is_not_walked_through_and_a_linked_tree_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("kept"), b"kept").unwrap();
        let root = dir.path().join("module");
        fs::create_dir(&root).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("system")).unwrap();
        tree(&root, 0o755, 0o644, (0, 0), SYSTEM).unwrap();
        assert_eq!(fs::read(outside.join("kept")).unwrap(), b"kept");
        let linked = dir.path().join("linked");
        std::os::unix::fs::symlink(&root, &linked).unwrap();
        assert!(tree(&linked, 0o755, 0o644, (0, 0), SYSTEM).is_err(), "a linked folder is refused");
    }
}
