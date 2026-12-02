//! The Magisk branches the recovery carries, and the verified boot page:
//! which branch to patch the boot image with, and whether verified boot's
//! checks are on.

use super::*;

/// The branches the install page offers to patch a boot image with, in
/// the order they are listed. A branch is either a Magisk-family apk the
/// ramdisk holds, whose own `update-binary` patches the boot image as it
/// does from any recovery, or a KernelPatch-family package, whose script
/// embeds a kernel patch image into the boot partition's kernel with
/// kptools: nothing here patches a boot image itself. The Magisk branches
/// come first, [`paths::MAGISK`], the KernelPatch ones follow in
/// [`paths::KPATCH`]'s order.
pub const MAGISK_BRANCHES: [&str; 6] = ["Magisk", "Magisk Alpha", "Kitsune Mask", "APatch", "FolkPatch", "Aster"];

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
