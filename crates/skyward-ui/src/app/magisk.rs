//! The Magisk page and the verified boot page: which branch to patch the
//! boot image with, and whether verified boot's checks are on.

use super::*;

/// A boot patch under way, or how it last ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MagiskJob {
    /// The branch being patched with, by its place among
    /// [`MAGISK_BRANCHES`].
    pub branch: usize,
    pub outcome: Option<JobEnd>,
}

/// The Magisk branches the recovery carries, in the order the page lists
/// them.
pub const MAGISK_BRANCHES: [&str; 3] = ["Magisk", "Magisk Alpha", "KitsuneMagisk Next"];

/// Verified boot's checks, as the runtime last read them: verity and
/// verification, or why they could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Avb {
    /// Both checks are on.
    On,
    /// Both checks are off.
    Off,
    /// One is on and the other is not.
    Mixed,
    /// They could not be read, for this reason.
    Unreadable(String),
    /// Not read yet.
    Unknown,
    /// Turning them on or off is under way.
    Setting,
    /// Turning them on or off failed, for this reason.
    Failed(String),
}

impl Avb {
    /// Whether both checks are on, where they were read.
    pub fn both_on(&self) -> Option<bool> {
        match self {
            Avb::On => Some(true),
            Avb::Off => Some(false),
            _ => None,
        }
    }
}

impl App {
    /// The boot patch with the branch at `place` among
    /// [`MAGISK_BRANCHES`] has started: its page follows how it goes.
    pub fn magisk_started(&mut self, branch: usize) {
        self.state.magisk = Some(MagiskJob { branch, outcome: None });
        self.state.magisk_began = Some(self.state.clock);
        self.refresh();
    }

    /// The boot patch ended, having written the boot partitions of
    /// `slots`, or failed for `why`.
    pub fn magisk_ended(&mut self, slots: Result<Vec<String>, String>, now: u64) {
        let branch = self.state.magisk.as_ref().map(|j| MAGISK_BRANCHES[j.branch]).unwrap_or_default();
        let said = match &slots {
            Ok(slots) => texts::magisk::patched(self.state.lang, branch, &slots.join(", ")),
            Err(why) => texts::magisk::failed(self.state.lang, why),
        };
        if let Some(job) = self.state.magisk.as_mut() {
            job.outcome = Some(match slots {
                Ok(_) => JobEnd::Done,
                Err(_) => JobEnd::Failed(String::new()),
            });
        }
        self.state.magisk = None;
        self.report(&said, now);
        self.refresh();
    }

    /// Verified boot's checks were read, or could not be for `why`.
    pub fn set_avb(&mut self, read: Result<(bool, bool), String>) {
        self.state.avb = match read {
            Ok((true, true)) => Avb::On,
            Ok((false, false)) => Avb::Off,
            Ok(_) => Avb::Mixed,
            Err(why) => Avb::Unreadable(why),
        };
        self.refresh();
    }

    /// Turning verified boot's checks on or off ended, having worked or
    /// failed for `why`.
    pub fn avb_ended(&mut self, worked: Result<(), String>, now: u64) {
        let l = self.state.lang;
        match worked {
            Ok(()) => self.state.avb = match self.state.avb.both_on() {
                Some(true) => Avb::Off,
                Some(false) => Avb::On,
                None => Avb::Unknown,
            },
            Err(why) => self.state.avb = Avb::Failed(why),
        }
        let said = match &self.state.avb {
            Avb::On => l.pick(texts::avb::ENABLED).to_string(),
            Avb::Off => l.pick(texts::avb::DISABLED).to_string(),
            Avb::Failed(_) => l.pick(texts::common::UNEXPECTED).to_string(),
            _ => String::new(),
        };
        if !said.is_empty() {
            self.report(&said, now);
        }
        self.refresh();
    }
}
