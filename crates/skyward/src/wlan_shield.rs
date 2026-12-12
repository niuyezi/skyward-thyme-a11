//! The decision behind hiding the phone's WLAN socket folder, kept apart
//! from the mounting itself so it can be tested without a phone.
//!
//! The folder `/data/vendor/wifi` belongs to the installed system. Its
//! supplicant runs as the wifi user and binds its control socket there, so
//! a recovery that changes the folder's owner or mode, or leaves files of
//! its own in it, leaves the phone with no WLAN until the data partition
//! is wiped. The recovery may therefore write in that folder only where
//! what it writes cannot reach the phone's own: behind a memory folder
//! mounted over it once the partition is mounted, or in the empty folder
//! the partition will be mounted over while it is not mounted yet. Every
//! other state is refused, and the WLAN is not brought up at all: failing
//! closed costs the recovery its radio, failing open costs the phone its
//! WLAN.

/// How the socket folder stands once it has been hidden, which is the
/// only state in which the socket places inside it may be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shield {
    /// A memory folder is mounted over the phone's own, so what is
    /// written there lives in memory and goes when the recovery does.
    Hidden,
    /// The data partition is not mounted, so the folder is the empty
    /// placeholder in the recovery's own ramdisk, hidden once the
    /// partition is mounted over it.
    Placeholder,
}

impl Shield {
    /// How the state is said in the log.
    pub(crate) fn said(self) -> &'static str {
        match self {
            Shield::Hidden => "hidden behind a memory folder",
            Shield::Placeholder => "the placeholder of a data partition not mounted yet",
        }
    }
}

/// What hiding the socket folder takes, from how things stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShieldPlan {
    /// It is hidden already; nothing is to be done.
    Already(Shield),
    /// The partition is not mounted: make the placeholder folder.
    MakePlaceholder,
    /// The partition is mounted and the phone's folder is there: mount a
    /// memory folder over it, and check that it took.
    MountMemory,
    /// Refuse, saying why. Nothing is created, owned, or moded, and the
    /// WLAN is not brought up.
    Refuse(&'static str),
}

/// Decide from how things stand: whether the data partition is mounted,
/// whether the socket folder is there and is a folder, and the filesystem
/// mounted on the folder itself where one is.
///
/// The caller reads those facts and hands them in; a fact it could not
/// read at all is its error to propagate before it gets here, because a
/// state that is not known is not a state that may be written in.
pub(crate) fn shield_plan(data_mounted: bool, folder: Option<bool>, mounted_on_folder: Option<&str>) -> ShieldPlan {
    // A memory folder already over it is the hidden state, whichever side
    // of the partition's mounting that was done on. Anything else mounted
    // there is not this recovery's doing and is not written into or
    // stacked over: what it is, is not known.
    match mounted_on_folder {
        Some("tmpfs") => return ShieldPlan::Already(Shield::Hidden),
        Some(_) => return ShieldPlan::Refuse("something that is not a memory folder is mounted on the WLAN socket folder"),
        None => {}
    }
    match (data_mounted, folder) {
        // The partition is not mounted, so the folder is the placeholder
        // in the ramdisk — or is not there yet, and is made there. Either
        // way nothing written in it reaches the phone's own.
        (false, None) => ShieldPlan::MakePlaceholder,
        (false, Some(true)) => ShieldPlan::Already(Shield::Placeholder),
        (false, Some(false)) => ShieldPlan::Refuse("the WLAN socket folder's place is taken by something that is not a folder"),
        // The partition is mounted and the phone's own folder is there:
        // hide it before anything is written in it.
        (true, Some(true)) => ShieldPlan::MountMemory,
        (true, Some(false)) => ShieldPlan::Refuse("the WLAN socket folder's place is taken by something that is not a folder"),
        // The partition is mounted and the phone has no such folder.
        // Making one would write to the phone's own partition — the very
        // thing the hiding exists to avoid — and the phone's own start
        // makes the folder with the owner and mode it wants. Refuse, and
        // let the WLAN stay down, rather than create it here.
        (true, None) => ShieldPlan::Refuse("the mounted data partition has no WLAN socket folder, and one is not made on the phone's own partition"),
    }
}

/// The name of the errno a write to a driver's switch was refused with,
/// for the log: the same refusal means different things by its number —
/// a node that is not there yet, a value the driver does not take, a node
/// the recovery may not write — and a log that only says "failed" cannot
/// tell them apart afterwards.
pub(crate) fn errno_name(errno: Option<i32>) -> &'static str {
    match errno {
        Some(2) => "ENOENT",
        Some(5) => "EIO",
        Some(13) => "EACCES",
        Some(19) => "ENODEV",
        Some(22) => "EINVAL",
        Some(_) => "another errno",
        None => "no errno",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mounted_partition_with_the_phones_folder_is_hidden_before_any_write() {
        assert_eq!(shield_plan(true, Some(true), None), ShieldPlan::MountMemory);
    }

    #[test]
    fn a_memory_folder_already_over_it_is_left_as_it_is() {
        assert_eq!(shield_plan(true, Some(true), Some("tmpfs")), ShieldPlan::Already(Shield::Hidden));
        assert_eq!(shield_plan(false, Some(true), Some("tmpfs")), ShieldPlan::Already(Shield::Hidden));
    }

    #[test]
    fn an_unmounted_partition_takes_the_placeholder() {
        assert_eq!(shield_plan(false, None, None), ShieldPlan::MakePlaceholder);
        assert_eq!(shield_plan(false, Some(true), None), ShieldPlan::Already(Shield::Placeholder));
    }

    #[test]
    fn a_mounted_partition_without_the_folder_is_refused_not_created_on() {
        // The fail-closed case: creating the folder here would write to
        // the phone's own partition.
        assert!(matches!(shield_plan(true, None, None), ShieldPlan::Refuse(_)));
    }

    #[test]
    fn an_unknown_mount_or_a_non_folder_is_refused() {
        assert!(matches!(shield_plan(true, Some(true), Some("f2fs")), ShieldPlan::Refuse(_)));
        assert!(matches!(shield_plan(false, Some(true), Some("ext4")), ShieldPlan::Refuse(_)));
        assert!(matches!(shield_plan(true, Some(false), None), ShieldPlan::Refuse(_)));
        assert!(matches!(shield_plan(false, Some(false), None), ShieldPlan::Refuse(_)));
    }

    #[test]
    fn a_refused_write_is_named_by_its_errno() {
        assert_eq!(errno_name(Some(22)), "EINVAL");
        assert_eq!(errno_name(Some(2)), "ENOENT");
        assert_eq!(errno_name(Some(13)), "EACCES");
        assert_eq!(errno_name(Some(999)), "another errno");
        assert_eq!(errno_name(None), "no errno");
    }
}
