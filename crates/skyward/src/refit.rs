//! Rebuilding the phone's own boot image around this recovery's ramdisk, on
//! a thread of its own so the page the button was pressed on stays live: the
//! boot partition is 192 MiB and reading it whole, laying the image out again
//! and writing it back takes long enough that doing it in the loop leaves the
//! screen frozen for as long as it runs.

use anyhow::{anyhow, Context, Result};
use std::fs::{self, OpenOptions};
use std::os::fd::RawFd;
use std::path::Path;

use crate::ui::SELF_IMG;
use skyward_bootimg::{Compression, Ramdisk, Wants};
use skyward_install::generation;

/// Why the donor's kernel cannot be made to carry this recovery's ramdisk.
pub use skyward_bootimg::Refused as Donor;

/// What a kernel needs before this recovery's ramdisk can be written beside
/// it: the switch that reads a ramdisk in place of the one that never does.
pub use skyward_bootimg::Reads;

/// Make `kernel` one that reads the ramdisk written beside it, where it
/// was built to skip it.
pub use skyward_bootimg::reads_ramdisk;

/// The two switch names `init/do_mounts.c` registers, which are separate
/// `__setup()` handlers compiled into the kernel's string table. The one
/// that reads a ramdisk is `want_initramfs`; the one that never reads one
/// is `skip_initramfs`.
#[cfg(test)]
const WANT: &[u8] = b"want_initramfs";
#[cfg(test)]
const SKIP: &[u8] = b"skip_initramfs";

/// What the kernel holds, by the two switch names `init/do_mounts.c`
/// registers: `want_initramfs` and `skip_initramfs` are separate
/// `__setup()` handlers compiled into the kernel's string table, so
/// neither the bootloader nor a boot image's command line overrides what
/// the kernel was built with.
#[cfg(test)]
fn refused_by(kernel: &[u8]) -> Option<Donor> {
    reads_ramdisk(&mut kernel.to_vec()).err()
}

/// What the thread tells once it is done.
pub enum Event {
    /// The image is at `SELF_IMG`, ready for the installer to write into the
    /// boot partition of the slot the phone runs from.
    Built,
    /// The image could not be built, and why.
    Failed(String),
    /// The phone's own boot image holds a kernel that would not read the
    /// ramdisk this rebuild puts beside it, so writing it back would leave
    /// the recovery unreachable. The page says which and what to do.
    Donor(Donor),
    /// This recovery is not of the same Android version as the system
    /// installed on the slot it runs from, or either version could not be
    /// told, so the boot image rebuilt around it would not start that
    /// system. Each version as it was read, where it could be.
    Mismatch { recovery: Option<String>, system: Option<String> },
}

pub struct Worker {
    worker: skyward_sys::worker::Worker<Event>,
}

impl Worker {
    /// Start rebuilding on a thread of its own. The work needs nothing from
    /// the pages, so it starts with nothing handed over.
    pub fn start() -> Result<Worker> {
        let worker = skyward_sys::worker::Worker::start("refit", move |teller| {
            let told = match build() {
                Ok(()) => Event::Built,
                Err(RefitError::Donor(which)) => Event::Donor(which),
                Err(RefitError::Mismatch { recovery, system }) => Event::Mismatch { recovery, system },
                Err(RefitError::Other(e)) => Event::Failed(format!("{e:#}")),
            };
            teller.tell(told);
        })?;
        Ok(Worker { worker })
    }

    /// Readable while events wait.
    pub fn fd(&self) -> RawFd {
        self.worker.fd()
    }

    /// The events since the last call.
    pub fn events(&self) -> Vec<Event> {
        self.worker.events()
    }
}

/// Why a rebuild ended without an image: the donor's kernel would not read
/// the ramdisk, which the page has to say in the language it speaks, or
/// anything else, which goes to the screen as the system words it.
pub enum RefitError {
    Donor(Donor),
    /// This recovery and the installed system are not of the same Android
    /// version, or either could not be told; each as it was read, where it
    /// could be. The page says so in the language it speaks.
    Mismatch { recovery: Option<String>, system: Option<String> },
    Other(anyhow::Error),
}

impl From<anyhow::Error> for RefitError {
    fn from(e: anyhow::Error) -> RefitError {
        RefitError::Other(e)
    }
}

/// Rebuild the phone's own boot image around this recovery's ramdisk, into
/// the recovery service's own folder where the installer reads it. The
/// ramdisk carried is this recovery's own, read back off the root it is
/// running on; the phone's own boot image is the donor whose kernel and
/// header are kept, so the phone starts on the kernel its system was built
/// for and the tempboot carries no second kernel.
fn build() -> Result<(), RefitError> {
    let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
    // The image rebuilt around this recovery's ramdisk starts the system
    // installed on the slot it runs from. A recovery of another Android
    // version carries another system's init, libraries and modules, and the
    // image of two versions does not start that system (thyme, 2026-12-22:
    // an Android 13 recovery rebuilt into an Android 12 system's boot left
    // the phone unable to start). The versions are compared first, and
    // where they differ, or either cannot be told, nothing is written.
    let recovery = generation::this_recovery();
    let system = generation::installed(slot);
    let agrees = match (recovery.as_deref(), system.as_deref()) {
        (Some(recovery), Some(system)) => generation::agrees(recovery, system),
        _ => None,
    };
    if agrees != Some(true) {
        let _ = skyward_sys::kmsg(&format!(
            "the boot image is not rebuilt: this recovery is Android {}, the installed system is Android {}",
            recovery.as_deref().unwrap_or("unknown"),
            system.as_deref().unwrap_or("unknown")
        ));
        return Err(RefitError::Mismatch { recovery, system });
    }
    let donor = Path::new(skyward_block::BY_NAME).join(format!("boot{}", slot.suffix()));
    if !donor.exists() {
        return Err(anyhow!("the phone has no {} to rebuild", donor.display()).into());
    }
    // Each step is said as it is reached: the rebuild runs on a thread of
    // its own and its failure only reaches the screen, which cannot be read
    // from a computer, so what it got through is the kernel log's to keep.
    let _ = skyward_sys::kmsg(&format!("rebuilding {} with the recovery environment into {SELF_IMG}", donor.display()));
    if let Some(parent) = Path::new(SELF_IMG).parent() {
        fs::create_dir_all(parent).with_context(|| format!("make {}", parent.display()))?;
    }
    // The ramdisk carried is this recovery's own, read back off the root it
    // is running on: the one known to work with the kernel the phone keeps,
    // whatever recovery the boot partition was carrying before.
    let carried = this_ramdisk(&donor)?;
    let first = image_for(&donor, &carried, SELF_IMG)?;
    // The image goes to the slot the phone runs from and to no other: the
    // two slots need not hold the same kernel — an update or a patch can
    // have left them a build apart — and a kernel written into the slot it
    // was not built for is one the phone's own modules refuse with ENOEXEC,
    // which leaves that slot with no recovery and no way to start. The
    // backup page is where the phone's own boot images are kept, so this
    // reads no copy of the other slot's and writes nothing to it.
    let _ = skyward_sys::kmsg(&format!("the boot image rebuilt from this recovery's ramdisk is at {first}"));
    Ok(())
}

/// The ramdisk the rebuilt image carries: this recovery's own, read back off
/// the root it is running on and packed as the kernel reads it.
///
/// A permanent install used to put this recovery's files into whatever
/// ramdisk the boot partition held, and a third-party ROM's boot image holds
/// another recovery whole — its own `init`, its own recovery rules, its own
/// policy — so what came out was two recoveries in one image: the phone
/// started its system and had no recovery to reach. The ramdisk this
/// recovery is running from is the one known to work with the kernel the
/// phone keeps, so that is what goes back.
///
/// Where the root cannot be read back whole — a file the recovery cannot
/// open, a tree larger than a boot partition can hold — the boot partition's
/// ramdisk is the base again, as it was before: an image of two recoveries
/// is worse than one with no recovery in it, but neither is worse than
/// writing nothing at all.
fn this_ramdisk(donor: &Path) -> Result<Vec<u8>> {
    match Ramdisk::of_running() {
        Ok(rd) => {
            let _ = skyward_sys::kmsg(&format!("this recovery runs from a ramdisk of {} entries", rd.entries.len()));
            rd.encode_with(Compression::Gzip).context("pack the ramdisk this recovery runs from")
        }
        Err(why) => {
            let _ = skyward_sys::kmsg(&format!(
                "this recovery's own ramdisk was not read back ({why:#}); the boot partition's is rebuilt round instead"
            ));
            carried_ramdisk(donor)
        }
    }
}

/// What this recovery's files are put into where the running ramdisk cannot
/// be read back: the one the phone's boot partition holds now.
///
/// The donor's ramdisk is the base: the installed system still starts from
/// it, first stage and all. What goes over it is the environment the
/// running recovery boots under, carried as the difference to the stock
/// ramdisk: a phone whose bootloader hands every start to the installed
/// system — Xiaomi's does on thyme, with `androidboot.force_normal_boot=1`
/// on every start, a recovery start included — can only come up in the
/// recovery from the third-party base's `init`, which reads the start for
/// itself. The stock `init` the donor carries reads the bootloader's flag
/// and goes on into the system whatever was asked for.
///
/// The installers go in from the running recovery's own files: pack leaves
/// them out of the carried difference, so they are not carried twice.
fn carried_ramdisk(donor: &Path) -> Result<Vec<u8>> {
    let mut carried = {
        let mut file = fs::File::open(donor).with_context(|| format!("read {}", donor.display()))?;
        skyward_bootimg::donor_ramdisk(&mut file).with_context(|| format!("unpack the ramdisk {}", donor.display()))?
    };
    let _ = skyward_sys::kmsg(&format!("{} holds a ramdisk of {} entries", donor.display(), carried.entries.len()));
    let wants = Wants {
        environment: skyward_config::ramdisk::ENV_RAMDISK,
        own: &skyward_config::ramdisk::OWN,
        installers: [&skyward_config::ramdisk::MAGISK, &skyward_config::ramdisk::KPATCH],
        tools: &skyward_config::ramdisk::KPATCH_TOOLS,
    };
    let packed = skyward_bootimg::merge(&mut carried, Path::new("/"), &wants)?;
    let _ = skyward_sys::kmsg(&format!("the recovery environment goes into a ramdisk of {} entries", carried.entries.len()));
    Ok(packed)
}

/// The image `donor` makes with this recovery's `ramdisk`, at `to`: the
/// donor's own header and kernel, with the kernel made one that reads the
/// ramdisk where it was built to skip it.
fn image_for(donor: &Path, ramdisk: &[u8], to: &str) -> Result<String, RefitError> {
    if !donor.exists() {
        return Err(anyhow!("the phone has no {} to rebuild", donor.display()).into());
    }
    // The donor's kernel is kept whole, so it has to be one that reads the
    // ramdisk written beside it. A kernel built to skip the ramdisk never
    // unpacks what this rebuild writes: the phone would start with no
    // recovery to reach and no way back from the system but a flash from a
    // computer. Where the kernel holds the one switch name that skips it,
    // that name is written as the one that reads it — the four bytes of the
    // name alone, which leaves the rest of the kernel as the build wrote it.
    // The donor is read for its head alone first, which is all this needs to
    // tell, so a kernel that cannot be used is refused before the 192 MiB
    // partition is read through and the ramdisk laid out again.
    let kernel = {
        let mut head = fs::File::open(donor).with_context(|| format!("read {}", donor.display()))?;
        let (_, mut kernel) = skyward_bootimg::donor_head(&mut head).context("read the kernel the phone's boot partition holds")?;
        match reads_ramdisk(&mut kernel) {
            Ok(Reads::Already) => {}
            Ok(Reads::Rewritten(at)) => {
                let _ = skyward_sys::kmsg(&format!(
                    "{} holds a kernel built to skip the ramdisk: its switch name at {at} is written as the one that reads it",
                    donor.display()
                ));
            }
            Err(which) => {
                let _ = skyward_sys::kmsg(&format!("{} holds a kernel that would not read the ramdisk: {which:?}", donor.display()));
                return Err(RefitError::Donor(which));
            }
        }
        kernel
    };
    let ramdisk_len = ramdisk.len() as u64;
    let mut ramdisk = std::io::Cursor::new(ramdisk);
    let mut donor_file = fs::File::open(donor).with_context(|| format!("read {}", donor.display()))?;
    let size = usize::try_from(skyward_block::size_bytes(donor)?).context("find the size of the boot partition")?;
    // Opened to read as well as write: the digest that goes into the vbmeta
    // image is taken by reading the image back out of the file just written,
    // and a file opened only to write cannot be read, which the read fails
    // on with EBADF. The seek past the image's end leaves the middle a hole,
    // so the file stays as small as what is in it.
    let mut out = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(to)
        .with_context(|| format!("write {to}"))?;
    let _ = skyward_sys::kmsg(&format!("the ramdisk of {ramdisk_len} bytes goes into an image of {size} bytes at {to}"));
    skyward_bootimg::refit_into_with_kernel(&mut out, &mut donor_file, &kernel, &mut ramdisk, ramdisk_len, "boot", size)
        .context("rebuild the boot image around this recovery's ramdisk")?;
    out.sync_all().context("the boot image rebuilt does not reach the disk")?;
    Ok(to.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A kernel whose string table holds `names` one after another, among
    /// other strings as a kernel's table does.
    fn kernel(names: &[&[u8]]) -> Vec<u8> {
        let mut out = b"some other strings\0".to_vec();
        for name in names {
            out.extend_from_slice(b"before=\0");
            out.extend_from_slice(name);
            out.extend_from_slice(b"\0after=\0");
        }
        out
    }

    #[test]
    fn a_kernel_that_already_reads_a_ramdisk_is_kept_as_it_is() {
        let mut k = kernel(&[WANT]);
        let before = k.clone();
        assert_eq!(reads_ramdisk(&mut k), Ok(Reads::Already));
        assert_eq!(k, before, "nothing is written where nothing needs to be");
        assert_eq!(refused_by(&before), None);
    }

    #[test]
    fn a_kernel_built_to_skip_the_ramdisk_is_made_to_read_it() {
        let mut k = kernel(&[SKIP]);
        let len = k.len();
        let at = k.windows(SKIP.len()).position(|w| w == SKIP).unwrap();
        assert_eq!(reads_ramdisk(&mut k), Ok(Reads::Rewritten(at)));
        assert_eq!(k.len(), len, "the kernel's length does not change");
        assert!(k.windows(WANT.len()).any(|w| w == WANT), "the name that reads it is in");
        assert!(!k.windows(SKIP.len()).any(|w| w == SKIP), "the name that skips it is gone");
        assert_eq!(refused_by(&k), None, "the kernel made over is one that reads a ramdisk");
    }

    #[test]
    fn only_the_four_bytes_of_the_name_are_written() {
        let mut k = kernel(&[SKIP]);
        let before = k.clone();
        let at = k.windows(SKIP.len()).position(|w| w == SKIP).unwrap();
        reads_ramdisk(&mut k).unwrap();
        let changed: Vec<usize> = (0..k.len()).filter(|&i| k[i] != before[i]).collect();
        assert_eq!(changed, (at..at + 4).collect::<Vec<_>>(), "four bytes, at the name's first four");
        assert_eq!(&k[at..at + 4], b"want");
        assert_eq!(&k[at + 4..at + SKIP.len()], b"_initramfs", "the rest of the name stays as the build wrote it");
    }

    #[test]
    fn a_kernel_without_either_name_is_refused() {
        let mut k = kernel(&[]);
        let before = k.clone();
        assert_eq!(reads_ramdisk(&mut k), Err(Donor::NeverReadsRamdisk));
        assert_eq!(k, before, "nothing is written to a kernel that cannot be made over");
        assert_eq!(refused_by(&before), Some(Donor::NeverReadsRamdisk));
    }

    #[test]
    fn a_kernel_holding_the_name_to_skip_twice_is_refused() {
        let mut k = kernel(&[SKIP, SKIP]);
        let before = k.clone();
        assert_eq!(reads_ramdisk(&mut k), Err(Donor::SkipsRamdisk));
        assert_eq!(k, before, "nothing is written where the switch cannot be told");
        assert_eq!(refused_by(&before), Some(Donor::SkipsRamdisk));
    }

    #[test]
    fn a_kernel_holding_both_names_is_one_that_already_reads_a_ramdisk() {
        let mut k = kernel(&[SKIP, WANT]);
        let before = k.clone();
        assert_eq!(reads_ramdisk(&mut k), Ok(Reads::Already));
        assert_eq!(k, before, "a kernel that reads a ramdisk already is kept whole");
    }

    #[test]
    fn a_name_spelled_as_the_kernel_spells_it_is_found() {
        // The string table holds the spelling the build used, which is not
        // always the lower case this code writes.
        let mut k = kernel(&[b"SKIP_INITRAMFS"]);
        assert_eq!(refused_by(&k), Some(Donor::SkipsRamdisk), "the name is found whatever its case");
        reads_ramdisk(&mut k).unwrap();
        assert!(k.windows(WANT.len()).any(|w| w.eq_ignore_ascii_case(WANT)), "and written in the kernel's own case");
        assert_eq!(&k[k.len() - b"\0after=\0".len() - SKIP.len()..][..4], b"want", "the four bytes are the lower case this writes");
    }
}
