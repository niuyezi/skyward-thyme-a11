//! Rebuilding the phone's own boot image around this recovery's ramdisk, on
//! a thread of its own so the page the button was pressed on stays live: the
//! boot partition is 192 MiB and reading it whole, laying the image out again
//! and writing it back takes long enough that doing it in the loop leaves the
//! screen frozen for as long as it runs.

use anyhow::{ensure, Context, Result};
use std::fs;
use std::io::Write;
use std::os::fd::RawFd;
use std::path::Path;

use crate::ui::{FINAL_RAMDISK_GZ, SELF_IMG};

/// What the thread tells once it is done.
pub enum Event {
    /// The image is at `SELF_IMG`, ready for the installer to write into the
    /// boot partition.
    Built,
    /// The image could not be built, and why.
    Failed(String),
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
                Err(e) => Event::Failed(format!("{e:#}")),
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

/// Rebuild the phone's own boot image around this recovery's ramdisk, into
/// the recovery service's own folder where the installer reads it. The
/// ramdisk a flash of the boot partition leaves is carried in the running
/// ramdisk; the phone's own boot image is the donor whose kernel and header
/// are kept, so the result is what a flash of the boot partition from a
/// computer would leave, and the tempboot carries no second kernel.
fn build() -> Result<()> {
    let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
    let donor = Path::new(skyward_block::BY_NAME).join(format!("boot{}", slot.suffix()));
    ensure!(donor.exists(), "the phone has no {} to rebuild", donor.display());
    if let Some(parent) = Path::new(SELF_IMG).parent() {
        fs::create_dir_all(parent).with_context(|| format!("make {}", parent.display()))?;
    }
    // The carried ramdisk is the boot image's ramdisk already, gzipped as the
    // kernel reads it; it is what a flash of the boot partition leaves.
    let ramdisk = fs::read(FINAL_RAMDISK_GZ).with_context(|| format!("read {FINAL_RAMDISK_GZ}"))?;
    let donor_bytes = fs::read(&donor).with_context(|| format!("read {}", donor.display()))?;
    let size = usize::try_from(skyward_block::size_bytes(&donor)?).context("find the size of the boot partition")?;
    let image = skyward_bootimg::refit(&donor_bytes, ramdisk, "boot", size).context("rebuild the boot image around this recovery's ramdisk")?;
    let mut out = fs::File::create(SELF_IMG).with_context(|| format!("write {SELF_IMG}"))?;
    out.write_all(&image).context("write the boot image rebuilt")?;
    out.sync_all().context("the boot image rebuilt does not reach the disk")?;
    let _ = skyward_sys::kmsg(&format!("the boot image rebuilt from this recovery's ramdisk is at {SELF_IMG}"));
    Ok(())
}
