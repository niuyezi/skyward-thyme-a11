//! Putting this recovery back into the boot partition of the slot that
//! starts next, where a package wrote its own boot image over the one it
//! was in.
//!
//! A phone whose recovery lives in boot has no recovery partition to keep
//! it in. A package that installs a system writes its own boot image into
//! the slot it installs to, and that image carries the system's own
//! recovery ramdisk, so what is left is a phone that starts its system and
//! has no recovery to reach at all until a computer puts one back.
//!
//! What goes back is not the boot image that was there before. A package
//! that installs a system brings a kernel the phone's own modules were
//! built for, and writing an older kernel over it is one those modules
//! refuse with ENOEXEC — no WLAN, no exFAT, and a kernel that is not the
//! one the new system was built on. So the boot image the install left is
//! the donor, and this recovery's own ramdisk is rebuilt into it: the same
//! rebuild a permanent install makes, on the image the package left.

use crate::image;
use anyhow::{Context, Result};
use skyward_bootimg::{Compression, Ramdisk};
use skyward_config::ramdisk as paths;
use skyward_sys::kmsg;
use skyward_vab::Slot;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

/// The name the rebuilt image is laid out for in the vbmeta image and the
/// footer, as the partition is named in the links among `dir`.
const PARTITION: &str = "boot";

/// Rebuild the boot partition of `slot` among the links in `dir` around
/// this recovery's own ramdisk and write it back, reading it back after.
///
/// The donor is what the install left: its header and its kernel are kept
/// whole, so the phone starts on the kernel its new system was built for,
/// and the ramdisk written beside it is this recovery's own. Where the
/// donor's kernel was built to skip the ramdisk, its switch name is
/// written as the one that reads it — the four bytes of that name alone,
/// which leaves the rest of the kernel as the build wrote it.
pub fn rebuild(dir: &Path, slot: Slot) -> Result<()> {
    let device = image::device(dir, PARTITION, slot);
    let mut donor = fs::File::open(&device).with_context(|| format!("read {}", device.display()))?;
    let (_, mut kernel) = skyward_bootimg::donor_head(&mut donor).context("read the kernel the boot partition holds")?;
    let _ = kmsg(&format!("install: rebuilding {} around this recovery's ramdisk", device.display()));
    // A kernel built to skip the ramdisk never unpacks what is written
    // beside it, so the phone would start with no recovery to reach and no
    // way back from the system but a flash from a computer.
    let skipped = rewrite_switch(&mut kernel);
    let _ = kmsg(&format!("install: {} holds a kernel of {} bytes, switch rewritten: {skipped}", device.display(), kernel.len()));
    let ramdisk = own_ramdisk().context("pack this recovery's ramdisk")?;
    let ramdisk_len = ramdisk.len() as u64;
    let size = usize::try_from(skyward_block::size_bytes(&device)?).context("find the size of the boot partition")?;
    // Written beside the partition rather than over it: an image that turns
    // out not to start leaves the partition as the install left it, which
    // is a phone that still starts its system.
    let staged = PathBuf::from("/skyward/run/reflash.img");
    if let Some(parent) = staged.parent() {
        fs::create_dir_all(parent).with_context(|| format!("make {}", parent.display()))?;
    }
    let mut out = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&staged)
        .with_context(|| format!("write {}", staged.display()))?;
    {
        let mut rd = std::io::Cursor::new(&ramdisk);
        skyward_bootimg::refit_into_with_kernel(&mut out, &mut donor, &kernel, &mut rd, ramdisk_len, PARTITION, size)
            .context("rebuild the boot image around this recovery's ramdisk")?;
    }
    out.sync_all().context("the boot image rebuilt does not reach the disk")?;
    drop(out);
    // Read back and compare before the partition is written over: the image
    // staged is the one that goes in, and a staged image that is not whole
    // is one to leave the partition alone for.
    let mut staged_bytes = Vec::new();
    fs::File::open(&staged).with_context(|| format!("read {}", staged.display()))?.read_to_end(&mut staged_bytes)?;
    ensure_whole(&staged_bytes, size)?;
    let mut from = OpenOptions::new().read(true).open(&staged).with_context(|| format!("read {}", staged.display()))?;
    image::flash(&mut from, staged_bytes.len() as u64, &[device.clone()], &mut |_, _| {})
        .with_context(|| format!("write {} back", device.display()))?;
    let _ = kmsg(&format!("install: {} holds this recovery again, {} bytes written", device.display(), staged_bytes.len()));
    Ok(())
}

/// Whether the image staged is whole: it starts as a boot image and holds
/// what its header says it does, up to the partition's size.
fn ensure_whole(bytes: &[u8], size: usize) -> Result<()> {
    anyhow::ensure!(bytes.starts_with(b"ANDROID!"), "the image staged is not a boot image");
    anyhow::ensure!(bytes.len() <= size, "the image staged is {} bytes, over the partition's {size}", bytes.len());
    Ok(())
}

/// Make `kernel` one that reads the ramdisk written beside it, where it
/// was built to skip it; whether it had to be.
fn rewrite_switch(kernel: &mut [u8]) -> bool {
    let places = |needle: &[u8]| -> Vec<usize> {
        let mut found = Vec::new();
        let mut at = 0;
        while let Some(found_at) = kernel[at..].windows(needle.len()).position(|w| w.eq_ignore_ascii_case(needle)) {
            let start = at + found_at;
            found.push(start);
            at = start + 1;
        }
        found
    };
    if !places(b"want_initramfs").is_empty() {
        return false;
    }
    let skips = places(b"skip_initramfs");
    let [at] = skips[..] else {
        return false;
    };
    kernel[at..at + 4].copy_from_slice(b"want");
    true
}

/// This recovery's own ramdisk, as the kernel reads it: what a flash of
/// the boot partition leaves, taken from the image this recovery carries of
/// itself and packed anew.
fn own_ramdisk() -> Result<Vec<u8>> {
    let carried = fs::read(paths::FINAL_RAMDISK).with_context(|| format!("read /{}", paths::FINAL_RAMDISK))?;
    let ramdisk = Ramdisk::decode(&carried).with_context(|| format!("unpack /{}", paths::FINAL_RAMDISK))?;
    ramdisk.encode_with(Compression::Gzip).context("pack the ramdisk anew")
}
