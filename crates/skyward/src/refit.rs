//! Rebuilding the phone's own boot image around this recovery's ramdisk, on
//! a thread of its own so the page the button was pressed on stays live: the
//! boot partition is 192 MiB and reading it whole, laying the image out again
//! and writing it back takes long enough that doing it in the loop leaves the
//! screen frozen for as long as it runs.

use anyhow::{anyhow, Context, Result};
use std::fs::{self, OpenOptions};
use std::os::fd::RawFd;
use std::path::Path;

use crate::ui::{FINAL_RAMDISK_GZ, SELF_IMG};
use skyward_bootimg::{Compression, Ramdisk};

/// Why the donor's kernel cannot carry this recovery's ramdisk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Donor {
    /// The kernel was built to skip the ramdisk whatever the bootloader
    /// asks, so a ramdisk written beside it is never unpacked.
    SkipsRamdisk,
    /// The kernel was built without the switch that reads the ramdisk at
    /// all, so it unpacks none whatever it is handed.
    NeverReadsRamdisk,
}

impl Donor {
    /// What the kernel holds, by the two switch names `init/do_mounts.c`
    /// registers: `want_initramfs` and `skip_initramfs` are separate
    /// `__setup()` handlers compiled into the kernel's string table, so
    /// neither the bootloader nor a boot image's command line overrides
    /// what the kernel was built with.
    pub fn of(kernel: &[u8]) -> Option<Donor> {
        let holds = |needle: &[u8]| kernel.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle));
        if holds(b"skip_initramfs") {
            return Some(Donor::SkipsRamdisk);
        }
        if !holds(b"want_initramfs") {
            return Some(Donor::NeverReadsRamdisk);
        }
        None
    }
}

/// What the thread tells once it is done.
pub enum Event {
    /// The image is at `SELF_IMG`, ready for the installer to write into the
    /// boot partition.
    Built,
    /// The image could not be built, and why.
    Failed(String),
    /// The phone's own boot image holds a kernel that would not read the
    /// ramdisk this rebuild puts beside it, so writing it back would leave
    /// the recovery unreachable. The page says which and what to do.
    Donor(Donor),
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
    Other(anyhow::Error),
}

impl From<anyhow::Error> for RefitError {
    fn from(e: anyhow::Error) -> RefitError {
        RefitError::Other(e)
    }
}

/// Rebuild the phone's own boot image around this recovery's ramdisk, into
/// the recovery service's own folder where the installer reads it. The
/// ramdisk a flash of the boot partition leaves is carried in the running
/// ramdisk; the phone's own boot image is the donor whose kernel and header
/// are kept, so the result is what a flash of the boot partition from a
/// computer would leave, and the tempboot carries no second kernel.
fn build() -> Result<(), RefitError> {
    let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
    let donor = Path::new(skyward_block::BY_NAME).join(format!("boot{}", slot.suffix()));
    if !donor.exists() {
        return Err(anyhow!("the phone has no {} to rebuild", donor.display()).into());
    }
    // The donor's kernel is kept whole, so it has to be one that reads the
    // ramdisk written beside it. A kernel a KernelPatch package patched
    // may have been built to skip it, and one so built never unpacks what
    // this rebuild writes: the phone would start with no recovery to reach
    // and no way back from the system but a flash from a computer. The
    // donor is read for its head alone first, which is all this needs to
    // tell, so a kernel that cannot be used is refused before the 192 MiB
    // partition is read through and the ramdisk laid out again.
    {
        let mut head = fs::File::open(&donor).with_context(|| format!("read {}", donor.display()))?;
        let (_, kernel) = skyward_bootimg::donor_head(&mut head).context("read the kernel the phone's boot partition holds")?;
        if let Some(which) = Donor::of(&kernel) {
            let _ = skyward_sys::kmsg(&format!("{} holds a kernel that would not read the ramdisk: {which:?}", donor.display()));
            return Err(RefitError::Donor(which));
        }
    }
    // Each step is said as it is reached: the rebuild runs on a thread of
    // its own and its failure only reaches the screen, which cannot be read
    // from a computer, so what it got through is the kernel log's to keep.
    let _ = skyward_sys::kmsg(&format!("rebuilding {} around {FINAL_RAMDISK_GZ} into {SELF_IMG}", donor.display()));
    if let Some(parent) = Path::new(SELF_IMG).parent() {
        fs::create_dir_all(parent).with_context(|| format!("make {}", parent.display()))?;
    }
    // The carried ramdisk is the boot image's ramdisk already, gzipped as
    // the kernel reads it; it is what a flash of the boot partition leaves.
    // Pack leaves the installers out of it, so the ramdisk the running
    // recovery holds and the one a permanent install leaves behind share
    // one copy of each: they are put in from this running recovery's own
    // files, and the archive is made anew, gzipped as the kernel reads it.
    let mut carried = Ramdisk::decode(&fs::read(FINAL_RAMDISK_GZ).with_context(|| format!("read {FINAL_RAMDISK_GZ}"))?)
        .with_context(|| format!("unpack {FINAL_RAMDISK_GZ}"))?;
    for path in skyward_config::ramdisk::MAGISK.iter().chain(skyward_config::ramdisk::KPATCH.iter()) {
        let data = fs::read(Path::new("/").join(path)).with_context(|| format!("read the installer /{path}"))?;
        carried.add(path, 0o644, data).with_context(|| format!("add /{path}"))?;
    }
    for path in skyward_config::ramdisk::KPATCH_TOOLS {
        let data = fs::read(Path::new("/").join(path)).with_context(|| format!("read the patcher /{path}"))?;
        carried.add(path, 0o755, data).with_context(|| format!("add /{path}"))?;
    }
    let carried = carried.encode_with(Compression::Gzip).context("pack the ramdisk carried anew")?;
    let ramdisk_len = carried.len() as u64;
    let mut ramdisk = std::io::Cursor::new(carried);
    let mut donor_file = fs::File::open(&donor).with_context(|| format!("read {}", donor.display()))?;
    let size = usize::try_from(skyward_block::size_bytes(&donor)?).context("find the size of the boot partition")?;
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
        .open(SELF_IMG)
        .with_context(|| format!("write {SELF_IMG}"))?;
    let _ = skyward_sys::kmsg(&format!("the ramdisk of {ramdisk_len} bytes goes into an image of {size} bytes"));
    skyward_bootimg::refit_into(&mut out, &mut donor_file, &mut ramdisk, ramdisk_len, "boot", size)
        .context("rebuild the boot image around this recovery's ramdisk")?;
    out.sync_all().context("the boot image rebuilt does not reach the disk")?;
    let _ = skyward_sys::kmsg(&format!("the boot image rebuilt from this recovery's ramdisk is at {SELF_IMG}"));
    Ok(())
}
