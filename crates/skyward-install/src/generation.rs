//! Which Android version a recovery or an installed system is.
//!
//! A boot image rebuilt around this recovery's ramdisk starts the system
//! the install left. A recovery of another Android version carries another
//! system's init, libraries and modules, so a boot image of two versions
//! does not start that system (thyme, 2026-12-22: an Android 13 recovery
//! rebuilt into an Android 12 system's boot). The versions are compared
//! before any rebuild, and where they differ, or either cannot be told, the
//! package's own boot image is left as it is.

use skyward_vab::Slot;

/// The Android version a release string names: the digits it starts with,
/// so that "12" and "12.1" are both 12; `None` when it names none, as a
/// codename does.
pub fn of_release(release: &str) -> Option<&str> {
    let release = release.trim();
    let digits = release.bytes().take_while(u8::is_ascii_digit).count();
    (digits > 0).then(|| &release[..digits])
}

/// The Android version a build fingerprint names, from its release field:
/// `Xiaomi/thyme/thyme:12/RKQ1.211001.001/V13.0.10.0.SGACNXM:user/release-keys`
/// is 12.
pub fn of_fingerprint(fingerprint: &str) -> Option<&str> {
    let mut fields = fingerprint.split(':');
    let _product = fields.next()?;
    let release = fields.next()?;
    of_release(release.split('/').next()?)
}

/// Whether two release strings name the same Android version; `None` when
/// either names none.
pub fn agrees(recovery: &str, system: &str) -> Option<bool> {
    Some(of_release(recovery)? == of_release(system)?)
}

/// The Android version this recovery is of, as its own ramdisk names it.
/// `ro.build.version.release` is set from the installed system over, so it
/// says nothing of the recovery; `ro.build.version.release_or_codename` is
/// left as the ramdisk carries it.
pub fn this_recovery() -> Option<String> {
    skyward_sys::prop("ro.build.version.release_or_codename").map(|release| release.trim().to_string()).filter(|release| !release.is_empty())
}

/// The Android version the installed system on `slot` is, from its build
/// props; the slot's partitions are to be mounted.
pub fn installed(slot: Slot) -> Option<String> {
    let props = skyward_info::installed_props(slot).ok()?;
    props.get("ro.build.version.release").map(|release| release.trim().to_string()).filter(|release| !release.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_names_the_digits_it_starts_with() {
        assert_eq!(of_release("12"), Some("12"));
        assert_eq!(of_release("13"), Some("13"));
        assert_eq!(of_release("12.1"), Some("12"), "a minor release is the same generation");
        assert_eq!(of_release(" 11 "), Some("11"));
        assert_eq!(of_release("Tiramisu"), None, "a codename names no generation");
        assert_eq!(of_release(""), None);
    }

    #[test]
    fn a_fingerprint_names_the_release_between_its_first_and_second_colon() {
        let a12 = "Xiaomi/thyme/thyme:12/RKQ1.211001.001/V13.0.10.0.SGACNXM:user/release-keys";
        assert_eq!(of_fingerprint(a12), Some("12"));
        let a16 = "Xiaomi/ishtar/ishtar:16/BP2A.250605.031.A3/OS3.0.306.0.WMACNXM:user/release-keys";
        assert_eq!(of_fingerprint(a16), Some("16"));
        assert_eq!(of_fingerprint("not a fingerprint"), None);
    }

    #[test]
    fn the_same_generation_agrees_and_another_does_not() {
        assert_eq!(agrees("12", "12"), Some(true));
        assert_eq!(agrees("12", "12.1"), Some(true));
        assert_eq!(agrees("13", "12"), Some(false));
        assert_eq!(agrees("13", "unknown"), None);
    }
}
