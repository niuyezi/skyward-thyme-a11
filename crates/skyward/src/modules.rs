//! The root solution the installed system runs and the modules it serves:
//! read from the data partition, and told what to do with them by the files
//! the solution reads there, which any of Magisk, KernelSU (SukiSU among
//! its forks) or APatch keeps the same way. A module zip is unpacked
//! without running the script it brings.
//!
//! Ported from venti1112/skyward-hummer commit 3119c43, without its
//! script-running half.

use anyhow::Result;
use skyward_root::Store;
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Where the solutions keep theirs, under the data partition. The pages
/// only ask for it once the owner's own files are open.
const ADB: &str = "/data/adb";

/// The solution and the modules it serves, for the pages to show.
pub fn read() -> Result<Store, String> {
    Store::read().map_err(|e| format!("{e:#}"))
}

/// Serve the module `id` at the next start, or leave it out of it.
pub fn serve(id: &str, served: bool) -> Result<()> {
    skyward_root::set_enabled(Path::new(ADB), id, served)
}

/// Have the solution take the module `id` away at the next start, or keep
/// it.
pub fn remove(id: &str, removed: bool) -> Result<()> {
    skyward_root::set_removing(Path::new(ADB), id, removed)
}

/// Leave every module out of the next start, giving how many were served.
pub fn disable_all() -> Result<usize> {
    skyward_root::disable_all(Path::new(ADB))
}

/// How installing a module ended.
#[derive(Clone)]
pub enum End {
    /// Put in place, or staged for the merge at the next start.
    Done,
    /// Stopped as asked, with nothing of the module left behind.
    Stopped,
    Failed(String),
}

/// What installing a module tells while it goes.
#[derive(Clone)]
pub enum Event {
    /// The files unpacked so far, of how many the zip holds.
    Unpacked { done: u64, total: u64 },
    Ended(End),
}

pub struct Worker {
    cancel: Arc<AtomicBool>,
    /// The screen lets it go once the work has ended.
    worker: skyward_sys::worker::Worker<Event>,
}

impl Worker {
    /// Unpack the module the zip at `path` holds into the store: a new
    /// module into `/data/adb/modules`, an update staged in
    /// `/data/adb/modules_update` for the merge at the next start. The
    /// script the zip brings is never run.
    pub fn start(path: PathBuf) -> Result<Worker> {
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let worker = skyward_sys::worker::Worker::start("modules", move |tell| {
            let unpacked = tell.clone();
            let done = skyward_root::install::add(Path::new(ADB), &path, &stop, &mut |told| {
                let skyward_root::install::Told::Unpacked { done, total } = told;
                unpacked.tell(Event::Unpacked { done, total });
            });
            tell.tell(Event::Ended(match done {
                Ok(added) => {
                    let _ = skyward_sys::kmsg(&format!(
                        "the module {} is {}",
                        added.id,
                        if added.staged { "staged in modules_update for the next start" } else { "put in modules" }
                    ));
                    End::Done
                }
                Err(e) if e.is::<skyward_root::Stopped>() => End::Stopped,
                Err(e) => End::Failed(format!("{e:#}")),
            }));
        })?;
        Ok(Worker { cancel, worker })
    }

    /// Readable while events wait.
    pub fn fd(&self) -> RawFd {
        self.worker.fd()
    }

    /// The events since the last call.
    pub fn events(&self) -> Vec<Event> {
        self.worker.events()
    }

    /// Ask the work to stop; it does between two files, and leaves
    /// nothing of the module behind.
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}
