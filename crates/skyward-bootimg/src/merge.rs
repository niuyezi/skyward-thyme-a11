//! Merging this recovery's files into the ramdisk a boot image already
//! holds, and making that image's kernel one that reads the ramdisk
//! written beside it.
//!
//! Both ways this recovery is made permanent go through here — the install
//! page's own image, built from the phone's boot partition as it stands,
//! and the install that puts it back after a package wrote its own boot
//! image over it — so that one rule governs what a rebuilt image carries.
//!
//! The donor's ramdisk is the base and stays whole. A kernel patcher's
//! work lives in the ramdisk's early files as much as in the kernel — the
//! `init` that runs before the recovery does, the contexts it is read
//! under, the rules that set the port up — and a rebuild that put another
//! ramdisk in its place would leave the phone starting from a kernel whose
//! patch expects files that are not there. A third-party recovery's own
//! files stay where they are too: the phone came up on them before this
//! rebuild, and what else they carry is not this recovery's to take away.
//!
//! What goes in is what this recovery needs to be itself: its binary, the
//! commands an install script looks for that are links to it, its config
//! and fonts, and the installers and patch tools it carries.

use crate::{Compression, Ramdisk};
use anyhow::{Context, Result};
use std::path::Path;

/// The two switch names `init/do_mounts.c` registers, which are separate
/// `__setup()` handlers compiled into the kernel's string table. The one
/// that reads a ramdisk is `want_initramfs`; the one that never reads one
/// is `skip_initramfs`.
const WANT: &[u8] = b"want_initramfs";
const SKIP: &[u8] = b"skip_initramfs";

/// Why the donor's kernel cannot be made to carry a ramdisk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The kernel holds the switch name that skips the ramdisk more than
    /// once, so which of them is the switch cannot be told.
    SkipsRamdisk,
    /// The kernel was built without the switch that reads the ramdisk at
    /// all, so it unpacks none whatever it is handed.
    NeverReadsRamdisk,
}

/// What a kernel needs before a ramdisk can be written beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reads {
    /// The kernel already reads a ramdisk, and is kept as it is.
    Already,
    /// The kernel was built to skip the ramdisk, and its one switch name
    /// was rewritten to the one that reads it, at this offset. The two
    /// names are the same length, so nothing else in the kernel moves.
    Rewritten(usize),
}

/// Where a kernel's own switch names lie in it, by case as the kernel was
/// built with them: the string table holds the spelling the build used.
fn places(kernel: &[u8], needle: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(found_at) = kernel[at..].windows(needle.len()).position(|w| w.eq_ignore_ascii_case(needle)) {
        let start = at + found_at;
        found.push(start);
        at = start + 1;
    }
    found
}

/// Make `kernel` one that reads the ramdisk written beside it, where it
/// was built to skip it.
///
/// A kernel built to skip the ramdisk holds `skip_initramfs` in its string
/// table where a kernel that reads one holds `want_initramfs`; both are
/// `__setup()` handlers of `init/do_mounts.c`, and the names are the same
/// length, so a kernel of the one sort becomes a kernel of the other by the
/// four bytes of that name alone. Nothing else in it changes: its code, its
/// module interface and every offset into it stay as they were, so the
/// modules the phone's vendor partition carries for it still load.
///
/// The phone's own boot images show both sorts: a package's untouched image
/// is built to skip the ramdisk, and the same package's image patched for
/// root holds the name that reads it, the two differing by those four bytes
/// alone. A kernel that holds neither name was built without the switch at
/// all and is refused, and so is one that holds the name to skip more than
/// once, where which of them is the handler cannot be told.
pub fn reads_ramdisk(kernel: &mut [u8]) -> std::result::Result<Reads, Refused> {
    if !places(kernel, WANT).is_empty() {
        return Ok(Reads::Already);
    }
    let skips = places(kernel, SKIP);
    let [at] = skips[..] else {
        // No name at all is a kernel built without the switch; more than
        // one name to skip is one whose handler cannot be told from the
        // rest of its strings.
        return Err(if skips.is_empty() { Refused::NeverReadsRamdisk } else { Refused::SkipsRamdisk });
    };
    // The four bytes of the name, spelled as the kernel holds them, so the
    // rest of the name stays as the build wrote it.
    kernel[at..at + 4].copy_from_slice(b"want");
    Ok(Reads::Rewritten(at))
}

/// What this recovery puts into a rebuilt ramdisk.
pub struct Wants<'a> {
    /// The binary init starts, which goes where a donor's own recovery
    /// binary is.
    pub binary: &'a str,
    /// The commands an install script looks for, each a link to the binary.
    pub commands: &'a [&'a str],
    /// The installers it carries, which go in as files: the Magisk branches
    /// and the kernel patchers, which are kept apart for who reads them.
    pub installers: [&'a [&'a str]; 2],
    /// The patch tools it carries, which go in as programs.
    pub tools: &'a [&'a str],
}

/// Merge what this recovery needs into `carried`, the donor's ramdisk as it
/// stands, and pack the result as the kernel reads it.
///
/// `own` is this recovery's own ramdisk, unpacked: its files under
/// `skyward/` and its binary come from it. `root` is where the installers
/// and the patch tools are read from, which its ramdisk is built without
/// and the running recovery holds as files.
///
/// The donor's entries stay, in the order it held them, except where this
/// recovery's own file goes over one of the same name: a name the donor
/// holds as something other than a regular file is dropped whole, for a
/// replace keeps the mode of what it writes over and has none to keep for a
/// folder or a link.
pub fn merge(carried: &mut Ramdisk, own: &Ramdisk, root: &Path, wants: &Wants<'_>) -> Result<Vec<u8>> {
    let put = |carried: &mut Ramdisk, path: &str, mode: u32, data: Vec<u8>| -> Result<()> {
        match carried.find(path) {
            Some(e) if e.is_file() => carried.replace(path, data).with_context(|| format!("replace /{path}")),
            Some(_) => {
                carried.remove_tree(path).with_context(|| format!("drop /{path}"))?;
                carried.add(path, mode, data).with_context(|| format!("add /{path}"))
            }
            None => carried.add(path, mode, data).with_context(|| format!("add /{path}")),
        }
    };
    // Init reads this rule file from the ramdisk's own `/system/etc/init`
    // folder, not from under `skyward/`. The donor has its own recovery's
    // rules there, so this one has restated the MTP trigger specifically to
    // go in beside them. It was left out when the merge took only the
    // `skyward/` tree, which left a permanent install with no file transfer
    // though the tempboot it came from served it.
    let rules = own
        .find("system/etc/init/skyward-mtp.rc")
        .context("this recovery's own ramdisk holds no file transfer rules")?;
    put(carried, "system/etc/init/skyward-mtp.rc", 0o644, rules.data.clone())?;
    for entry in own.entries.iter().filter(|e| !e.is_dir() && e.name.starts_with("skyward/")) {
        put(carried, &entry.name, entry.mode, entry.data.clone())?;
    }
    // The donor's stock init reads the stock sepolicy and starts the stock
    // recovery, which this recovery's own files are not built for. The init
    // and sepolicy the running recovery boots under replace them, so a
    // permanent install starts this recovery in the same environment the
    // tempboot does. The first-stage files the system boots from stay as
    // they are: the init reads them before it takes its own root, so the
    // system still starts from this image.
    for (name, mode) in [("system/bin/init", 0o755), ("sepolicy", 0o644), ("file_contexts", 0o644), ("file_contexts.bin", 0o644)] {
        let path = root.join(name);
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if !meta.is_file() {
            continue;
        }
        let data = std::fs::read(&path).with_context(|| format!("read /{name}"))?;
        put(carried, name, mode, data)?;
    }
    // The recovery environment this recovery runs in: its own ramdisk is
    // built on a complete recovery base (TWRP's), but the donor's ramdisk is
    // the phone's stock one, which lacks the services, libraries and tools
    // the recovery needs to start. The running recovery's root filesystem
    // holds them, so the permanent install carries the same environment the
    // tempboot does. Only files the donor does not already hold are added,
    // so the stock first-stage files and the stock SELinux policy stay.
    const ENVIRONMENT: &[&str] = &[
        "init.recovery.qcom.rc",
        "init.recovery.hardware.rc",
        "init.recovery.ldconfig.rc",
        "init.recovery.logd.rc",
        "init.recovery.service.rc",
        "init.recovery.usb.rc",
        "init.recovery.hlthchrg.rc",
    ];
    const ENVIRONMENT_DIRS: &[&str] = &[
        "system/etc/init",
        "system/etc/selinux",
        "system/lib64",
        "system/bin",
        "vendor/lib64",
        "vendor/bin",
        "vendor/etc/selinux",
        "magiskpatch",
        "sbin",
    ];
    for name in ENVIRONMENT {
        if carried.entries.iter().any(|d| d.name == *name) {
            continue;
        }
        let path = root.join(name);
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if !meta.is_file() {
            continue;
        }
        let mode = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o777;
        let data = std::fs::read(&path).with_context(|| format!("read /{name}"))?;
        put(carried, name, 0o100000 | mode, data)?;
    }
    for dir in ENVIRONMENT_DIRS {
        let path = root.join(dir);
        let Ok(entries) = std::fs::read_dir(&path) else { continue };
        for entry in entries.flatten() {
            let Some(basename) = entry.file_name().to_str().map(|s| s.to_string()) else { continue };
            let name = format!("{dir}/{basename}");
            if carried.entries.iter().any(|d| d.name == name) {
                continue;
            }
            // The recovery binary itself is put in below from `own`, so the
            // running copy is not read here.
            if name == wants.binary {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
            if !meta.is_file() {
                continue;
            }
            let mode = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o777;
            let data = std::fs::read(entry.path()).with_context(|| format!("read /{name}"))?;
            put(carried, &name, 0o100000 | mode, data)?;
        }
    }
    let (_, recovery) = wants.binary.rsplit_once('/').expect("the recovery binary is in a folder");
    let binary = own.find(wants.binary).context("this recovery's own ramdisk holds no recovery binary")?;
    put(carried, wants.binary, 0o755, binary.data.clone())?;
    for command in wants.commands {
        // A donor that is another recovery's holds its own program of the
        // same name, as TWRP's does for avbctl: this recovery's binary is
        // what these commands are, so a plain file there gives way to the
        // link.
        if carried.link(command, recovery).is_err() {
            carried.remove_tree(command)?;
            carried.link(command, recovery)?;
        }
    }
    // The installers and the patch tools, which this recovery's own ramdisk
    // is built without and the running recovery holds as files.
    for path in wants.installers.iter().flat_map(|set| set.iter()) {
        let data = std::fs::read(root.join(path)).with_context(|| format!("read /{path}"))?;
        put(carried, path, 0o644, data)?;
    }
    for path in wants.tools {
        let data = std::fs::read(root.join(path)).with_context(|| format!("read /{path}"))?;
        put(carried, path, 0o755, data)?;
    }
    carried.encode_with(Compression::Gzip).context("pack the ramdisk carried anew")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Entry;

    fn file(name: &str, data: &[u8]) -> Entry {
        Entry {
            name: name.to_string(),
            mode: 0o100644,
            uid: 0,
            gid: 0,
            mtime: 0,
            nlink: 1,
            dev: (0, 0),
            rdev: (0, 0),
            data: data.to_vec(),
        }
    }

    #[test]
    fn the_merge_brings_init_rules_and_leaves_the_system_first_stage_alone() {
        let mut donor = Ramdisk { entries: vec![file("first_stage_ramdisk/system/bin/e2fsck", b"system"), file("prop.default", b"stock")] };
        let own = Ramdisk {
            entries: vec![
                file("system/etc/init/skyward-mtp.rc", b"on fs\n"),
                file("system/bin/recovery", b"skyward"),
            ],
        };
        let empty: &[&str] = &[];
        let wants = Wants { binary: "system/bin/recovery", commands: empty, installers: [empty, empty], tools: empty };
        let root = tempfile::tempdir().unwrap();
        let packed = merge(&mut donor, &own, root.path(), &wants).unwrap();
        assert!(packed.starts_with(&[0x1f, 0x8b]));
        assert_eq!(donor.find("system/etc/init/skyward-mtp.rc").unwrap().data, b"on fs\n");
        assert_eq!(donor.find("first_stage_ramdisk/system/bin/e2fsck").unwrap().data, b"system");
        assert_eq!(donor.find("prop.default").unwrap().data, b"stock");
    }

    #[test]
    fn the_merge_brings_the_recovery_environment_from_the_running_root() {
        let mut donor = Ramdisk {
            entries: vec![
                file("first_stage_ramdisk/system/bin/e2fsck", b"system"),
                file("system/lib64/libc.so", b"donor-libc"),
                file("system/etc/init/hw/init.rc", b"donor-init"),
            ],
        };
        let own = Ramdisk {
            entries: vec![
                file("system/etc/init/skyward-mtp.rc", b"on fs\n"),
                file("system/bin/recovery", b"skyward"),
            ],
        };
        let empty: &[&str] = &[];
        let wants = Wants { binary: "system/bin/recovery", commands: empty, installers: [empty, empty], tools: empty };
        let root = tempfile::tempdir().unwrap();
        // The running recovery's root filesystem holds the recovery
        // environment. The donor's libc is kept, the missing binder is added.
        std::fs::create_dir_all(root.path().join("system/lib64")).unwrap();
        std::fs::write(root.path().join("system/lib64/libc.so"), b"running-libc").unwrap();
        std::fs::write(root.path().join("system/lib64/libbinder.so"), b"running-binder").unwrap();
        std::fs::create_dir_all(root.path().join("system/etc/init")).unwrap();
        std::fs::write(root.path().join("system/etc/init/init.recovery.rc"), b"recovery-rules").unwrap();
        std::fs::create_dir_all(root.path().join("sbin")).unwrap();
        std::fs::write(root.path().join("sbin/sh"), b"shell").unwrap();
        let packed = merge(&mut donor, &own, root.path(), &wants).unwrap();
        assert!(packed.starts_with(&[0x1f, 0x8b]));
        // Recovery environment files that were missing are added from the
        // running root.
        assert_eq!(donor.find("system/lib64/libbinder.so").unwrap().data, b"running-binder");
        assert_eq!(donor.find("system/etc/init/init.recovery.rc").unwrap().data, b"recovery-rules");
        assert_eq!(donor.find("sbin/sh").unwrap().data, b"shell");
        // Donor files that already exist are kept, not overwritten.
        assert_eq!(donor.find("system/lib64/libc.so").unwrap().data, b"donor-libc");
        assert_eq!(donor.find("system/etc/init/hw/init.rc").unwrap().data, b"donor-init");
        // System first stage is left alone.
        assert_eq!(donor.find("first_stage_ramdisk/system/bin/e2fsck").unwrap().data, b"system");
    }
}
