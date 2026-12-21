//! Merging this recovery's files into the ramdisk a boot image already
//! holds, and making that image's kernel one that reads the ramdisk
//! written beside it.
//!
//! What a permanent install carries is this recovery's own ramdisk, read
//! back off the root it runs on. This is what such a rebuild falls back to
//! where that cannot be read, and it holds the rule a rebuild round a donor
//! keeps: the donor's ramdisk stays whole, and only what this recovery
//! needs to be itself goes over it.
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

/// The names a Magisk-patched ramdisk is known by, and where the shim and
/// Magisk's init go when one is made permanent. They match
/// `skyward_config::ramdisk`.
const INIT: &str = "init";
const STOCK_INIT: &str = "system/bin/init";
const STOCK_INIT_REAL: &str = "system/bin/init.real";
const MAGISK_INIT: &str = "skyward/magiskinit";
const OLD_MAGISK_INIT: &str = "magiskinit";
const MAGISK_CHAIN: &str = "skyward/magisk-chain";

/// What a ramdisk entry's mode says it is, and the kind a link is: the
/// commands an install script runs are links to the recovery's own binary,
/// and a link that went in as a file would leave the script running the
/// name it points at instead of the command.
const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;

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

/// What this recovery puts into the ramdisk a permanent install rebuilds
/// the boot partition around.
pub struct Wants<'a> {
    /// The recovery environment the running recovery boots under, as the
    /// difference to the stock ramdisk: the `init` that reads the start for
    /// itself, the policy it runs under, and the services and libraries a
    /// start in the recovery needs, gzipped and carried in this recovery's
    /// own ramdisk.
    pub environment: &'a str,
    /// The files this recovery needs to be itself beyond its program — its
    /// configuration and its typefaces — which go in as files at the modes
    /// the running recovery holds them at. They are read from the running
    /// recovery's own tree, which no partition is mounted over, and are
    /// left out of the environment difference so they are not carried
    /// twice.
    pub own: &'a [&'a str],
    /// The installers it carries, which go in as files: the Magisk branches
    /// and the kernel patchers, which are kept apart for who reads them.
    pub installers: [&'a [&'a str]; 2],
    /// The patch tools it carries, which go in as programs.
    pub tools: &'a [&'a str],
}

/// Put the recovery environment this recovery boots under into `carried`,
/// the ramdisk the phone's boot partition holds, with the installers and
/// the patch tools this recovery carries, and pack the result as the kernel
/// reads it.
///
/// The environment is the difference to the stock ramdisk, carried gzipped
/// at `wants.environment` in the running recovery's own ramdisk: the `init`
/// that reads the start for itself, the policy it runs under, and the
/// services and libraries a start in the recovery needs. It is read from
/// that file and not from the running root: by the time an install runs,
/// the phone's own partitions are mounted over `/system` and `/vendor`, so
/// what is there is the installed system's files, not the ramdisk's — a
/// rebuild that read them there would take in the whole of them and the
/// image would no longer fit the partition.
///
/// The donor's entries stay, in the order it held them, except where an
/// environment file goes over one of the same name: a name the donor holds
/// as something other than a regular file is dropped whole, for a replace
/// keeps the mode of what it writes over and has none to keep for a folder
/// or a link.
pub fn merge(carried: &mut Ramdisk, root: &Path, wants: &Wants<'_>) -> Result<Vec<u8>> {
    let put = |carried: &mut Ramdisk, path: &str, mode: u32, data: Vec<u8>| -> Result<()> {
        // A link is put in as a link, pointed where the entry points: the
        // commands an install script runs are links to the recovery's own
        // binary, and one written as a file holding the name would leave
        // the script running that name — which starts the recovery itself
        // and ends the install.
        if mode & S_IFMT == S_IFLNK {
            let target = String::from_utf8(data).with_context(|| format!("read the link /{path}"))?;
            if carried.find(path).is_some_and(|e| e.mode & S_IFMT != S_IFLNK) {
                carried.remove_tree(path).with_context(|| format!("drop /{path}"))?;
            }
            return carried.link(path, &target).with_context(|| format!("point /{path} to {target}"));
        }
        match carried.find(path) {
            Some(e) if e.is_file() => carried.replace(path, data).with_context(|| format!("replace /{path}")),
            Some(_) => {
                carried.remove_tree(path).with_context(|| format!("drop /{path}"))?;
                carried.add(path, mode & 0o777, data).with_context(|| format!("add /{path}"))
            }
            None => carried.add(path, mode & 0o777, data).with_context(|| format!("add /{path}")),
        }
    };
    // The stock recovery's own UI images are not read by Skyward, and a
    // permanent image of the 128 MiB boot partition cannot hold them beside
    // the installers the ramdisk carries (it overflows by about 2 MiB): the
    // rebuild leaves them out, as the packer does for the built image.
    if carried.find("res/images").is_some() {
        carried.remove_tree("res/images")?;
    }
    let environment_file = std::fs::read(root.join(wants.environment)).with_context(|| format!("read /{}", wants.environment))?;
    let environment = Ramdisk::decode(&environment_file).with_context(|| format!("unpack /{}", wants.environment))?;
    // A Magisk-patched donor keeps its own init at `/init`: writing the
    // shim over it without keeping it would cut Magisk's chain and leave
    // the installed system without root. Keep Magisk's init under
    // `skyward/magiskinit`; for a system start the shim hands `/init` back
    // to it, and Magisk's init restores the stock init from `.backup/init`
    // and runs its own first-stage chain untouched. The stock init stays
    // where Magisk left it (`/system/bin/init`).
    //
    // Only Magisk's own folders mark a patched image: a lone `magiskinit`
    // file can be left behind after Magisk's own uninstall has put `/init`
    // back to the stock init, and must not be taken for a live patch. A
    // folder counts whether the archive holds its own entry or only what is
    // under it, as a rebuild that put an entry in without its parents would
    // leave it.
    let held = |carried: &Ramdisk, name: &str| {
        let under = format!("{name}/");
        carried.entries.iter().any(|e| e.name == name || e.name.starts_with(&under))
    };
    let magisk = held(carried, ".backup") || held(carried, "overlay.d") || held(carried, "magisk");
    if magisk {
        if carried.find(MAGISK_INIT).is_none() {
            let orig = carried
                .find(OLD_MAGISK_INIT)
                .filter(|e| e.is_file())
                .or_else(|| carried.find(INIT).filter(|e| e.is_file()));
            if let Some(orig) = orig {
                let mode = orig.mode & 0o777;
                let data = orig.data.clone();
                put(carried, MAGISK_INIT, mode, data)?;
            }
        }
        if carried.find(OLD_MAGISK_INIT).is_some() {
            carried.remove_tree(OLD_MAGISK_INIT)?;
        }
        // Repair an image rebuilt by the earlier layout (shim at
        // `/system/bin/init`, stock init moved to `/system/bin/init.real`):
        // put the stock init back where Magisk's chain expects it.
        if let Some(real) = carried.find(STOCK_INIT_REAL).filter(|e| e.is_file()) {
            let mode = real.mode & 0o777;
            let data = real.data.clone();
            put(carried, STOCK_INIT, mode, data)?;
            carried.remove_tree(STOCK_INIT_REAL)?;
        }
    } else {
        // No live Magisk patch: drop what an earlier layout or Magisk's
        // own restore left behind, so a KernelPatch install is not refused
        // and the rebuilt image carries nothing stale.
        for stale in [MAGISK_INIT, MAGISK_CHAIN, OLD_MAGISK_INIT] {
            if carried.find(stale).is_some() {
                carried.remove_tree(stale)?;
            }
        }
        if let Some(real) = carried.find(STOCK_INIT_REAL).filter(|e| e.is_file()) {
            let mode = real.mode & 0o777;
            let data = real.data.clone();
            put(carried, STOCK_INIT, mode, data)?;
            carried.remove_tree(STOCK_INIT_REAL)?;
        }
    }
    for entry in environment.entries.iter().filter(|e| !e.is_dir()) {
        put(carried, &entry.name, entry.mode, entry.data.clone())?;
    }
    // The environment goes in as the difference it is, and the file holding
    // it goes in beside, for a start from the boot partition has no other
    // copy: the install page reads this to offer a rebuild, and the rebuild
    // that puts this recovery back after a package wrote a system over the
    // boot partition reads it to know what the difference was. Without it a
    // permanent start can neither be made permanent again nor kept through
    // an install, and the page loses both rows as soon as it is made one.
    put(carried, wants.environment, 0o644, environment_file)?;
    if magisk {
        put(carried, MAGISK_CHAIN, 0o644, Vec::new())?;
    }
    for path in wants.own {
        let data = std::fs::read(root.join(path)).with_context(|| format!("read /{path}"))?;
        put(carried, path, 0o644, data)?;
    }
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
    fn the_merge_puts_the_environment_into_the_donor_ramdisk() {
        // The donor is the phone's own ramdisk: it carries the stock init
        // and the stock libc, and the system's first stage.
        let mut donor = Ramdisk {
            entries: vec![
                file("first_stage_ramdisk/system/bin/e2fsck", b"system"),
                file("system/bin/init", b"stock-init"),
                file("system/lib64/libc.so", b"stock-libc"),
                file("prop.default", b"stock"),
            ],
        };
        // The carried environment is the difference to it: the third-party
        // base's init, its libc, and a service the stock ramdisk lacks.
        let environment = Ramdisk {
            entries: vec![
                file("system/bin/init", b"recovery-init"),
                file("system/lib64/libc.so", b"recovery-libc"),
                file("system/etc/init/skyward-mtp.rc", b"on fs\n"),
            ],
        };
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("skyward")).unwrap();
        std::fs::write(root.path().join("skyward/env-ramdisk.cpio.gz"), environment.encode_with(Compression::Gzip).unwrap()).unwrap();
        std::fs::write(root.path().join("skyward/device.toml"), b"config").unwrap();
        std::fs::write(root.path().join("skyward/MiSansVF.ttf"), b"font").unwrap();
        std::fs::create_dir_all(root.path().join("skyward/magisk")).unwrap();
        std::fs::write(root.path().join("skyward/magisk/Magisk.apk"), b"magisk").unwrap();
        std::fs::create_dir_all(root.path().join("skyward/kpatch")).unwrap();
        std::fs::write(root.path().join("skyward/kpatch/kptools"), b"kptools").unwrap();
        let wants = Wants {
            environment: "skyward/env-ramdisk.cpio.gz",
            own: &["skyward/device.toml", "skyward/MiSansVF.ttf"],
            installers: [&["skyward/magisk/Magisk.apk"], &[]],
            tools: &["skyward/kpatch/kptools"],
        };
        let packed = merge(&mut donor, root.path(), &wants).unwrap();
        assert!(packed.starts_with(&[0x1f, 0x8b]));
        // The environment goes over what the donor holds, and what it lacks
        // is added.
        assert_eq!(donor.find("system/bin/init").unwrap().data, b"recovery-init");
        assert_eq!(donor.find("system/lib64/libc.so").unwrap().data, b"recovery-libc");
        assert_eq!(donor.find("system/etc/init/skyward-mtp.rc").unwrap().data, b"on fs\n");
        // This recovery's own files go in from the running recovery's tree.
        assert_eq!(donor.find("skyward/device.toml").unwrap().data, b"config");
        assert_eq!(donor.find("skyward/MiSansVF.ttf").unwrap().data, b"font");
        // The installers go in from the running recovery's files.
        assert_eq!(donor.find("skyward/magisk/Magisk.apk").unwrap().data, b"magisk");
        assert_eq!(donor.find("skyward/kpatch/kptools").unwrap().data, b"kptools");
        // The file the environment was read from goes in as well: a start
        // from the boot partition has no other copy of it, and the page and
        // the rebuild that keeps this recovery through an install both read
        // it from the ramdisk they are in.
        let carried = donor.find("skyward/env-ramdisk.cpio.gz").expect("the environment file goes into the rebuilt ramdisk");
        assert!(carried.is_file());
        assert_eq!(Ramdisk::decode(&carried.data).unwrap().entries.len(), environment.entries.len());
        // What is not in the environment is the donor's own still: the
        // system's first stage and the stock properties stay as they were.
        assert_eq!(donor.find("first_stage_ramdisk/system/bin/e2fsck").unwrap().data, b"system");
        assert_eq!(donor.find("prop.default").unwrap().data, b"stock");
        // A second rebuild of the image reads it back from there, so the
        // difference is applied again and nothing of it is lost.
        merge(&mut donor, root.path(), &wants).unwrap();
        assert_eq!(donor.find("system/bin/init").unwrap().data, b"recovery-init");
        assert!(donor.find("skyward/env-ramdisk.cpio.gz").is_some());
    }

    #[test]
    fn a_magisk_patched_donor_keeps_magisk_init_beside_the_shim() {
        let mut donor = Ramdisk {
            entries: vec![
                file("init", b"magiskinit"),
                file("system/bin/init", b"stock-init"),
                file(".backup/init", b"/system/bin/init"),
                file(".backup/.magisk", b"config"),
                file("overlay.d/sbin/magisk64.xz", b"magisk"),
                file("prop.default", b"stock"),
            ],
        };
        let environment = Ramdisk {
            entries: vec![file("init", b"shim"), file("prop.default", b"recovery")],
        };
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("skyward")).unwrap();
        std::fs::write(root.path().join("skyward/env-ramdisk.cpio.gz"), environment.encode_with(Compression::Gzip).unwrap()).unwrap();
        let wants = Wants {
            environment: "skyward/env-ramdisk.cpio.gz",
            own: &[],
            installers: [&[], &[]],
            tools: &[],
        };
        merge(&mut donor, root.path(), &wants).unwrap();
        // The shim stands at /init; Magisk's init is kept under skyward/,
        // and the stock init stays where Magisk left it for its own chain.
        assert_eq!(donor.find("init").unwrap().data, b"shim");
        assert_eq!(donor.find("skyward/magiskinit").unwrap().data, b"magiskinit");
        assert!(donor.find("magiskinit").is_none());
        assert_eq!(donor.find("system/bin/init").unwrap().data, b"stock-init");
        assert!(donor.find("skyward/magisk-chain").is_some());
        assert_eq!(donor.find(".backup/init").unwrap().data, b"/system/bin/init");
        assert_eq!(donor.find(".backup/.magisk").unwrap().data, b"config");
        assert_eq!(donor.find("overlay.d/sbin/magisk64.xz").unwrap().data, b"magisk");
        assert_eq!(donor.find("prop.default").unwrap().data, b"recovery");
        // A second rebuild keeps Magisk's init, not the shim that now
        // stands at /init.
        merge(&mut donor, root.path(), &wants).unwrap();
        assert_eq!(donor.find("init").unwrap().data, b"shim");
        assert_eq!(donor.find("skyward/magiskinit").unwrap().data, b"magiskinit");
        assert_eq!(donor.find("system/bin/init").unwrap().data, b"stock-init");
    }

    #[test]
    fn a_magisk_image_from_the_earlier_layout_puts_the_stock_init_back() {
        let mut donor = Ramdisk {
            entries: vec![
                file("init", b"magiskinit"),
                file("system/bin/init", b"shim"),
                file("system/bin/init.real", b"stock-init"),
                file(".backup/.magisk", b"config"),
                file("overlay.d/sbin/magisk64.xz", b"magisk"),
            ],
        };
        let environment = Ramdisk {
            entries: vec![file("init", b"shim")],
        };
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("skyward")).unwrap();
        std::fs::write(root.path().join("skyward/env-ramdisk.cpio.gz"), environment.encode_with(Compression::Gzip).unwrap()).unwrap();
        let wants = Wants {
            environment: "skyward/env-ramdisk.cpio.gz",
            own: &[],
            installers: [&[], &[]],
            tools: &[],
        };
        merge(&mut donor, root.path(), &wants).unwrap();
        assert_eq!(donor.find("init").unwrap().data, b"shim");
        assert_eq!(donor.find("skyward/magiskinit").unwrap().data, b"magiskinit");
        assert!(donor.find("magiskinit").is_none());
        assert_eq!(donor.find("system/bin/init").unwrap().data, b"stock-init");
        assert!(donor.find("system/bin/init.real").is_none());
        assert!(donor.find("skyward/magisk-chain").is_some());
    }

    #[test]
    fn a_magisk_image_kept_at_the_root_moves_magisk_init_under_skyward() {
        let mut donor = Ramdisk {
            entries: vec![
                file("init", b"shim"),
                file("magiskinit", b"magiskinit"),
                file("system/bin/init", b"stock-init"),
                file(".backup/.magisk", b"config"),
                file("overlay.d/sbin/magisk64.xz", b"magisk"),
            ],
        };
        let environment = Ramdisk {
            entries: vec![file("init", b"shim")],
        };
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("skyward")).unwrap();
        std::fs::write(root.path().join("skyward/env-ramdisk.cpio.gz"), environment.encode_with(Compression::Gzip).unwrap()).unwrap();
        let wants = Wants {
            environment: "skyward/env-ramdisk.cpio.gz",
            own: &[],
            installers: [&[], &[]],
            tools: &[],
        };
        merge(&mut donor, root.path(), &wants).unwrap();
        assert_eq!(donor.find("init").unwrap().data, b"shim");
        assert_eq!(donor.find("skyward/magiskinit").unwrap().data, b"magiskinit");
        assert!(donor.find("magiskinit").is_none());
        assert_eq!(donor.find("system/bin/init").unwrap().data, b"stock-init");
        assert!(donor.find("skyward/magisk-chain").is_some());
    }

    #[test]
    fn the_commands_an_install_script_runs_stay_links_to_the_recovery() {
        // The environment carries the command links as links to the
        // recovery binary, and a rebuild must keep them links: written as
        // files holding the name `recovery`, a script running `unzip` would
        // run `recovery` instead and start the recovery service again.
        let mut donor = Ramdisk { entries: vec![file("system/bin/init", b"stock-init")] };
        let mut unzip = file("system/bin/unzip", b"recovery");
        unzip.mode = S_IFLNK | 0o755;
        let environment = Ramdisk { entries: vec![unzip] };
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("skyward")).unwrap();
        std::fs::write(root.path().join("skyward/env-ramdisk.cpio.gz"), environment.encode_with(Compression::Gzip).unwrap()).unwrap();
        let wants = Wants { environment: "skyward/env-ramdisk.cpio.gz", own: &[], installers: [&[], &[]], tools: &[] };
        merge(&mut donor, root.path(), &wants).unwrap();
        let link = donor.find("system/bin/unzip").unwrap();
        assert_eq!(link.mode & S_IFMT, S_IFLNK, "a command stays a link");
        assert_eq!(link.data, b"recovery");
        // A file someone put where the link goes is dropped for the link.
        let mut with_file = Ramdisk { entries: vec![file("system/bin/unzip", b"recovery")] };
        merge(&mut with_file, root.path(), &wants).unwrap();
        assert_eq!(with_file.find("system/bin/unzip").unwrap().mode & S_IFMT, S_IFLNK);
        assert_eq!(with_file.find("system/bin/unzip").unwrap().data, b"recovery");
    }

    #[test]
    fn a_magisk_restore_leaves_no_mark_for_another_patcher() {
        let mut donor = Ramdisk {
            entries: vec![
                {
                    let mut link = file("init", b"/system/bin/init");
                    link.mode = 0o120750;
                    link
                },
                file("magiskinit", b"magiskinit"),
                file("skyward/magisk-chain", b""),
                file("system/bin/init", b"stock-init"),
            ],
        };
        let environment = Ramdisk {
            entries: vec![file("init", b"shim")],
        };
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("skyward")).unwrap();
        std::fs::write(root.path().join("skyward/env-ramdisk.cpio.gz"), environment.encode_with(Compression::Gzip).unwrap()).unwrap();
        let wants = Wants {
            environment: "skyward/env-ramdisk.cpio.gz",
            own: &[],
            installers: [&[], &[]],
            tools: &[],
        };
        merge(&mut donor, root.path(), &wants).unwrap();
        // Magisk's own uninstall put /init back to the stock init and left
        // no live patch: the shim stands at /init and nothing marks the
        // image as Magisk's any more.
        assert_eq!(donor.find("init").unwrap().data, b"shim");
        assert!(donor.find("magiskinit").is_none());
        assert!(donor.find("skyward/magiskinit").is_none());
        assert!(donor.find("skyward/magisk-chain").is_none());
        assert_eq!(donor.find("system/bin/init").unwrap().data, b"stock-init");
    }
}
