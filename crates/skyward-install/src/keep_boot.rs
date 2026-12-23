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
use skyward_bootimg::Wants;
use skyward_config::ramdisk as paths;
use skyward_sys::kmsg;
use skyward_vab::Slot;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

/// The name the rebuilt image is laid out for in the vbmeta image and the
/// footer, as the partition is named in the links among `dir`.
const PARTITION: &str = "boot";

/// Rebuild the boot partition of `slot` among the links in `dir` around the
/// ramdisk the partition holds, with this recovery's environment put over
/// it, and write it back, reading it back after.
///
/// The donor is what the install left: its header and its kernel are kept
/// whole, so the phone starts on the kernel its new system was built for,
/// and the ramdisk carried is the donor's own with this recovery's
/// environment put into it, so the installed system starts from what its ROM
/// built. Where the donor's kernel was built to skip the ramdisk, its switch
/// name is written as the one that reads it — the four bytes of that name
/// alone, which leaves the rest of the kernel as the build wrote it.
pub fn rebuild(dir: &Path, slot: Slot) -> Result<()> {
    let device = image::device(dir, PARTITION, slot);
    let mut donor = fs::File::open(&device).with_context(|| format!("read {}", device.display()))?;
    let (_, mut kernel) = skyward_bootimg::donor_head(&mut donor).context("read the kernel the boot partition holds")?;
    let _ = kmsg(&format!("install: rebuilding {} around this recovery's ramdisk", device.display()));
    // A kernel built to skip the ramdisk never unpacks what is written
    // beside it, so the phone would start with no recovery to reach and no
    // way back from the system but a flash from a computer.
    let reads = skyward_bootimg::reads_ramdisk(&mut kernel)
        .map_err(|why| anyhow::anyhow!("{} holds a kernel that would not read the ramdisk: {why:?}", device.display()))?;
    let _ = kmsg(&format!("install: {} holds a kernel of {} bytes, reads the ramdisk: {reads:?}", device.display(), kernel.len()));
    let ramdisk = this_ramdisk(&device, &mut donor)?;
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
    // The image staged is checked before the partition is written over, and
    // then written from the same handle: an image that is not whole is one
    // to leave the partition alone for. Its length is asked of the file
    // rather than read into memory, which the image itself never needs.
    let mut from = OpenOptions::new().read(true).open(&staged).with_context(|| format!("read {}", staged.display()))?;
    let len = from.metadata().with_context(|| format!("find the size of {}", staged.display()))?.len();
    ensure_whole(&mut from, len, size)?;
    image::flash(&mut from, len, &[device.clone()], &mut |_, _| {})
        .with_context(|| format!("write {} back", device.display()))?;
    let _ = kmsg(&format!("install: {} holds this recovery again, {len} bytes written", device.display()));
    Ok(())
}

/// Whether the image staged is whole: it starts as a boot image and is not
/// longer than the partition it goes into. `image` is left where it was
/// found, at the image's start.
fn ensure_whole(image: &mut fs::File, len: u64, size: usize) -> Result<()> {
    anyhow::ensure!(usize::try_from(len).is_ok_and(|len| len <= size), "the image staged is {len} bytes, over the partition's {size}");
    let mut magic = [0u8; 8];
    image.read_exact(&mut magic).with_context(|| format!("read the first bytes of the image staged"))?;
    anyhow::ensure!(magic.starts_with(b"ANDROID!"), "the image staged is not a boot image");
    Ok(())
}

/// The ramdisk the rebuilt image carries: the boot partition's own, with the
/// recovery environment and this recovery's files put into it and nothing
/// else of it taken away.
///
/// This phone's boot partition holds the port ROM's own boot image, and its
/// ramdisk is the one the installed system starts from as much as the one a
/// recovery starts from: the first-stage init, the default properties, the
/// uevent rules and what the boot keeps under `/vendor` are read out of it
/// on every start. Reading this recovery's root back and packing that
/// instead put what the recovery writes while it runs into the image the
/// system starts from — the HIDL descriptions it offers, the labels it
/// copies, the loader it links — and left the folders the installed system
/// was mounted over as empty ones (thyme, 2026-12-23: a permanent install
/// left the system's WLAN off, and only a permanent install did). So the
/// boot partition's ramdisk is the base here, and what goes over it is only
/// what this recovery carries beyond it.
///
/// Where the environment cannot be read to carry over, nothing is written:
/// an image the system may not start from is worse than the boot image the
/// package left in place.
fn this_ramdisk(device: &Path, donor: &mut fs::File) -> Result<Vec<u8>> {
    carried_ramdisk(device, donor)
}

/// What this recovery's files are put into: the ramdisk the boot partition
/// holds now, with the recovery environment and this recovery's own files put
/// into it and nothing else of it taken away.
fn carried_ramdisk(device: &Path, donor: &mut fs::File) -> Result<Vec<u8>> {
    let mut carried = skyward_bootimg::donor_ramdisk(donor).with_context(|| format!("unpack the ramdisk {}", device.display()))?;
    let _ = kmsg(&format!("{} holds a ramdisk of {} entries", device.display(), carried.entries.len()));
    let wants = Wants {
        environment: paths::ENV_RAMDISK,
        own: &paths::OWN,
        installers: [&paths::MAGISK, &paths::KPATCH],
        tools: &paths::KPATCH_TOOLS,
    };
    let packed = skyward_bootimg::merge(&mut carried, Path::new("/"), &wants)?;
    let _ = kmsg(&format!("the recovery environment goes into a ramdisk of {} entries", carried.entries.len()));
    Ok(packed)
}
