//! Patching the boot image for root with one of the Magisk branches the
//! ramdisk carries, on a thread of its own so the screen keeps up. The
//! branch's apk holds everything its patcher needs: the script, the
//! binaries, the busybox it runs them with. The patcher is run the way an
//! install script is, with the boot image to patch as its argument, and
//! the image it writes goes back into the boot partition of the slots the
//! phone runs from.

use anyhow::{ensure, Context, Result};
use skyward_sys::worker::Worker;
use std::fs;
use std::os::fd::RawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

/// Where the patcher works: the recovery's own writable folder.
const WORK: &str = "/skyward/run/magisk";
/// The boot image the patcher patches, read from the boot partition.
const BOOT: &str = "boot.img";
/// The image the patcher writes, as Magisk's repack names it.
const NEW_BOOT: &str = "new-boot.img";

/// One of the Magisk branches the ramdisk carries, as the advanced page
/// offers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Branch {
    Magisk,
    Alpha,
    Kitsune,
}

impl Branch {
    /// Where the ramdisk carries this branch's installer.
    fn apk(self) -> &'static str {
        match self {
            Branch::Magisk => "/skyward/magisk/Magisk.apk",
            Branch::Alpha => "/skyward/magisk/MagiskAlpha.apk",
            Branch::Kitsune => "/skyward/magisk/KitsuneMagiskNext.apk",
        }
    }

    /// What the page that patches with this branch is named.
    pub fn name(self) -> &'static str {
        match self {
            Branch::Magisk => "Magisk",
            Branch::Alpha => "Magisk Alpha",
            Branch::Kitsune => "KitsuneMagisk Next",
        }
    }
}

/// How a patch ended: the image written, or why it was not.
pub enum Ended {
    /// The patched image was written to the boot partitions of these slots.
    Patched(Vec<String>),
    Failed(String),
}

/// A patch under way, which the screen lets go once it has ended.
pub struct Patcher {
    worker: Worker<Ended>,
}

impl Patcher {
    /// Patch the boot image of the current slot's boot partition with
    /// `branch`, writing the patched image back into the boot partitions
    /// of both slots.
    pub fn start(branch: Branch) -> Result<Patcher> {
        let worker = Worker::start("magisk", move |tell| {
            tell.tell(match patch(branch) {
                Ok(slots) => Ended::Patched(slots),
                Err(e) => Ended::Failed(format!("{e:#}")),
            });
        })?;
        Ok(Patcher { worker })
    }

    /// Readable while the patch works.
    pub fn fd(&self) -> RawFd {
        self.worker.fd()
    }

    /// How the patch ended, once it has.
    pub fn ended(&self) -> Option<Ended> {
        self.worker.events().into_iter().next()
    }
}

/// Patch the boot image with `branch` and write it back; gives the slots
/// whose boot partition was written.
fn patch(branch: Branch) -> Result<Vec<String>> {
    let work = Path::new(WORK);
    let _ = fs::remove_dir_all(work);
    fs::create_dir_all(work).with_context(|| format!("make {}", work.display()))?;
    // The branch's installer, taken apart where its patcher looks for its
    // parts: the script and the binaries of the phone's architecture. The
    // apk names its binaries as Android libraries, `libmagiskboot.so` and
    // the rest, while the script calls them by their plain names,
    // `./magiskboot` and the rest, so each is written under the name the
    // script calls it by. `init-ld` is taken too: the script compresses it
    // into the ramdisk it builds, and a patcher without it ends before it
    // writes its image.
    let apk = fs::File::open(branch.apk()).with_context(|| format!("open {}", branch.apk()))?;
    let mut zip = zip::ZipArchive::new(apk).with_context(|| format!("read {}", branch.apk()))?;
    let parts = [
        ("assets/boot_patch.sh", "boot_patch.sh"),
        ("assets/util_functions.sh", "util_functions.sh"),
        ("lib/arm64-v8a/libmagiskboot.so", "magiskboot"),
        ("lib/arm64-v8a/libmagiskinit.so", "magiskinit"),
        ("lib/arm64-v8a/libmagisk.so", "magisk"),
        ("lib/arm64-v8a/libinit-ld.so", "init-ld"),
        ("lib/arm64-v8a/libbusybox.so", "libbusybox.so"),
    ];
    for (name, as_named) in parts {
        let mut entry = zip.by_name(name).with_context(|| format!("open {name} in {}", branch.apk()))?;
        let to = work.join(as_named);
        let mut out = fs::File::create(&to).with_context(|| format!("make {}", to.display()))?;
        std::io::copy(&mut entry, &mut out).with_context(|| format!("write {}", to.display()))?;
        fs::set_permissions(&to, fs::Permissions::from_mode(0o755)).with_context(|| format!("make {} runnable", to.display()))?;
    }
    // The boot image to patch, read from the current slot's boot partition.
    let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
    let boot = Path::new(skyward_block::BY_NAME).join(format!("boot{}", slot.suffix()));
    let mut from = fs::File::open(&boot).with_context(|| format!("open {}", boot.display()))?;
    let mut to = fs::File::create(work.join(BOOT)).with_context(|| format!("make {}", work.join(BOOT).display()))?;
    std::io::copy(&mut from, &mut to).with_context(|| format!("read {}", boot.display()))?;
    // The patcher runs as an install script does: from its folder, with the
    // busybox it carries as its shell and the image to patch as its
    // argument. What it prints goes to the log the screen shows, and on a
    // failure the tail of it goes with the error, for the script says why it
    // ended where the exit status alone does not.
    let out = fs::File::create(work.join("patcher.log")).with_context(|| format!("make {}", work.join("patcher.log").display()))?;
    let status = Command::new(work.join("libbusybox.so"))
        .arg("sh")
        .arg("boot_patch.sh")
        .arg(BOOT)
        .current_dir(work)
        .env("PATH", format!("{}:/sbin:/system/bin:/system/xbin", work.display()))
        .env("KEEPVERITY", "true")
        .env("KEEPFORCEENCRYPT", "true")
        .env("PATCHVBMETAFLAG", "false")
        .env("RECOVERYMODE", "false")
        .env("BOOTMODE", "false")
        .stdout(out.try_clone().context("share the patcher's log")?)
        .stderr(std::process::Stdio::null())
        .status()
        .with_context(|| format!("run {}'s boot patcher", branch.name()))?;
    if !status.success() {
        let said = fs::read_to_string(work.join("patcher.log")).unwrap_or_default();
        let mut tail: Vec<&str> = said.lines().rev().take(5).collect();
        tail.reverse();
        anyhow::bail!("{}'s boot patcher ended with {status}; it said: {}", branch.name(), tail.join(" | "));
    }
    let patched = work.join(NEW_BOOT);
    ensure!(patched.exists(), "the boot patcher wrote no {}", patched.display());
    // The patched image goes back into the boot partitions of both slots,
    // as a flash of a boot image does.
    let dir = Path::new(skyward_block::BY_NAME);
    let mut slots = Vec::new();
    for slot in [skyward_vab::Slot::A, skyward_vab::Slot::B] {
        let device = dir.join(format!("boot{}", slot.suffix()));
        if !device.exists() {
            continue;
        }
        let mut from = fs::File::open(&patched).with_context(|| format!("open {}", patched.display()))?;
        let mut to = fs::OpenOptions::new().write(true).open(&device).with_context(|| format!("open {}", device.display()))?;
        std::io::copy(&mut from, &mut to).with_context(|| format!("write {}", device.display()))?;
        to.sync_all().with_context(|| format!("sync {}", device.display()))?;
        slots.push(slot.suffix().trim_start_matches('_').to_string());
    }
    ensure!(!slots.is_empty(), "the phone has no boot partition to write");
    let _ = fs::remove_dir_all(work);
    Ok(slots)
}
