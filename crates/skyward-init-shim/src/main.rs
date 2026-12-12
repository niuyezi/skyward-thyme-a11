//! The first program of a boot ramdisk Skyward was made permanent in,
//! standing where `init` stands.
//!
//! The phone's bootloader hands every start to the installed system
//! (`androidboot.force_normal_boot=1`, a recovery start included), so
//! the stock init alone can never bring the recovery up from the boot
//! partition. This shim reads the start for itself — the mark a
//! temporary image carries, a recovery request the system left in
//! misc, the mode the bootloader named — and hands over to the stock
//! init either way: as it stands for a system start, and with the
//! first stage hidden for a recovery start, which is how the stock
//! init knows to run the ramdisk's own recovery instead of switching
//! to the installed system.
//!
//! Anything it cannot read is a system start: a phone that boots its
//! system is recoverable, one that loops into a broken recovery is
//! not. The one exception is a start already known to come from
//! memory, whose image holds nothing else to boot.
//!
//! Not yet proven on the phone: which mark a start by the keys
//! carries on thyme is unmeasured, so a key start is read from the
//! misc request and the bootloader's mode word alone until the three
//! starts' command lines are recorded on the device.

// The decision serves the phone and the host tests.
#![cfg_attr(any(not(target_os = "android"), test), allow(dead_code))]
// On the phone the C library calls `main` itself: Rust's own start
// asks it where the main thread's stack is, which bionic reads from
// /proc, and nothing has mounted /proc yet.
#![cfg_attr(all(target_os = "android", not(test)), no_main)]

use skyward_config::ramdisk;

/// Which start this is, and what said so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    /// The installed system, exactly as the stock image boots it.
    System,
    /// The recovery in this ramdisk, asked for by `why`.
    Recovery(&'static str),
}

/// One `key=value` word of a kernel command line, or one
/// `key = "value"` line of bootconfig.
fn word<'a>(cmdline: &'a str, bootconfig: &'a str, key: &str) -> Option<&'a str> {
    for token in cmdline.split_whitespace() {
        if let Some(value) = token.strip_prefix(key).and_then(|rest| rest.strip_prefix('=')) {
            if !value.is_empty() {
                return Some(value.trim_matches('"'));
            }
        }
    }
    for line in bootconfig.lines() {
        if let Some((name, value)) = line.split_once('=') {
            if name.trim() == key {
                let value = value.trim().trim_matches('"');
                if !value.is_empty() {
                    return Some(value);
                }
            }
        }
    }
    None
}

/// The command a bootloader message in misc carries: its first
/// 32 bytes, NUL-terminated.
fn bcb_command(raw: &[u8]) -> &str {
    let field = &raw[..raw.len().min(32)];
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    std::str::from_utf8(&field[..end]).unwrap_or("")
}

/// Read the start from what the bootloader and the system left:
/// the temporary image's own mark first, then a recovery request in
/// misc, then the mode the bootloader named. `force_normal_boot`
/// alone says nothing on this phone — the bootloader sets it on
/// every start — but a start it leaves at `0` is one the stock init
/// itself would run as the recovery, so it is read that way here.
fn decide(cmdline: &str, bootconfig: &str, bcb: &str) -> Start {
    if word(cmdline, bootconfig, ramdisk::TEMPBOOT_PARAM) == Some("1") {
        return Start::Recovery("skyward.tempboot=1");
    }
    if matches!(bcb, "boot-recovery" | "boot-fastboot" | "boot-rescue") {
        return Start::Recovery("misc asks for the recovery");
    }
    if word(cmdline, bootconfig, "androidboot.mode") == Some("recovery") {
        return Start::Recovery("androidboot.mode=recovery");
    }
    if word(cmdline, bootconfig, "androidboot.force_normal_boot") == Some("0") {
        return Start::Recovery("androidboot.force_normal_boot=0");
    }
    Start::System
}

#[cfg(not(target_os = "android"))]
fn main() {
    eprintln!("init-shim runs only on the phone, as the ramdisk's first program");
    std::process::exit(1);
}

/// The program as the C library starts it, with none of Rust's own
/// start before it.
#[cfg(all(target_os = "android", not(test)))]
#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: libc::c_int, argv: *const *const libc::c_char) -> libc::c_int {
    let args: Vec<String> = (1..argc.max(0))
        .filter_map(|i| unsafe { std::ffi::CStr::from_ptr(*argv.add(i as usize)) }.to_str().ok().map(str::to_string))
        .collect();
    sys::run(&args)
}

#[cfg(target_os = "android")]
mod sys {
    use super::{bcb_command, decide, Start};
    use skyward_config::ramdisk;
    use std::ffi::CString;
    use std::fs;
    use std::io::{Read, Write};
    use std::path::Path;

    fn c(text: &str) -> CString {
        CString::new(text).expect("no NUL in a path or a word")
    }

    fn mount(source: &str, at: &str, kind: &str) {
        // Already mounted is as good as mounted here; anything else
        // leaves the reads below to fail into a system start.
        unsafe {
            libc::mount(c(source).as_ptr(), c(at).as_ptr(), c(kind).as_ptr(), 0, std::ptr::null());
        }
    }

    fn unmount(at: &str) {
        unsafe {
            libc::umount2(c(at).as_ptr(), libc::MNT_DETACH);
        }
    }

    fn kmsg(line: &str) {
        if let Ok(mut f) = fs::OpenOptions::new().write(true).open("/dev/kmsg") {
            let _ = writeln!(f, "<6>skyward-init-shim: {line}");
        }
    }

    /// The misc partition's device, found the way ueventd would name
    /// it: sysfs says which block device carries the name, devtmpfs
    /// holds the node. No by-name links exist this early.
    fn misc_device() -> Option<String> {
        for entry in fs::read_dir("/sys/class/block").ok()?.flatten() {
            let Ok(uevent) = fs::read_to_string(entry.path().join("uevent")) else { continue };
            let field = |key: &str| uevent.lines().find_map(|l| l.strip_prefix(key));
            if field("PARTNAME=") == Some("misc") {
                if let Some(name) = field("DEVNAME=") {
                    return Some(format!("/dev/{name}"));
                }
            }
        }
        None
    }

    fn bcb() -> String {
        let Some(device) = misc_device() else { return String::new() };
        let mut raw = [0u8; 2048];
        match fs::File::open(&device).and_then(|mut f| f.read_exact(&mut raw)) {
            Ok(()) => bcb_command(&raw).to_string(),
            Err(_) => String::new(),
        }
    }

    pub fn run(args: &[String]) -> libc::c_int {
        mount("proc", "/proc", "proc");
        mount("sysfs", "/sys", "sysfs");
        mount("devtmpfs", "/dev", "devtmpfs");
        let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
        let bootconfig = fs::read_to_string("/proc/bootconfig").unwrap_or_default();
        let start = decide(&cmdline, &bootconfig, &bcb());
        kmsg(&format!("start read as {start:?}"));
        if let Start::Recovery(_) = start {
            // Hide the first stage for this start alone: the stock
            // init then runs the ramdisk's own recovery instead of
            // switching to the installed system. The ramdisk root is
            // the kernel's tmpfs, so the rename lasts one start.
            let first = Path::new("/").join(ramdisk::FIRST_STAGE);
            if first.exists() {
                let hidden = Path::new("/.skyward-first-stage-hidden");
                if let Err(e) = fs::rename(&first, hidden) {
                    kmsg(&format!("the first stage could not be hidden: {e}"));
                }
            }
        }
        // Leave the mounts to the stock init, which makes its own.
        unmount("/dev");
        unmount("/sys");
        unmount("/proc");
        let init = c(&format!("/{}", ramdisk::STOCK_INIT));
        let mut argv: Vec<CString> = vec![c("init")];
        argv.extend(args.iter().map(|a| c(a)));
        let pointers: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).chain([std::ptr::null()]).collect();
        unsafe {
            libc::execv(init.as_ptr(), pointers.as_ptr());
        }
        // The first program may not exit: the kernel panics. Stay.
        kmsg("the stock init could not be started; holding here");
        loop {
            unsafe { libc::sleep(3600) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_temporary_image_starts_the_recovery() {
        assert_eq!(decide("console=tty0 skyward.tempboot=1", "", ""), Start::Recovery("skyward.tempboot=1"));
        assert_eq!(decide("", "skyward.tempboot = \"1\"\n", ""), Start::Recovery("skyward.tempboot=1"));
        // A value the packer refuses to write is not the mark.
        assert_eq!(decide("skyward.tempboot=0", "", ""), Start::System);
    }

    #[test]
    fn a_request_in_misc_starts_the_recovery() {
        for command in ["boot-recovery", "boot-fastboot", "boot-rescue"] {
            assert!(matches!(decide("", "", command), Start::Recovery(_)), "{command}");
        }
        for command in ["", "bootonce-bootloader", "bootloader"] {
            assert_eq!(decide("", "", command), Start::System, "{command:?}");
        }
    }

    #[test]
    fn the_bootloaders_mode_and_force_word_are_read_as_init_reads_them() {
        assert!(matches!(decide("androidboot.mode=recovery", "", ""), Start::Recovery(_)));
        assert!(matches!(decide("", "androidboot.mode = \"recovery\"\n", ""), Start::Recovery(_)));
        assert!(matches!(decide("androidboot.force_normal_boot=0", "", ""), Start::Recovery(_)));
        // The word this phone's bootloader sets on every start, and
        // the charger start, are system starts.
        assert_eq!(decide("androidboot.force_normal_boot=1", "", ""), Start::System);
        assert_eq!(decide("androidboot.mode=charger androidboot.force_normal_boot=1", "", ""), Start::System);
        assert_eq!(decide("", "androidboot.force_normal_boot = \"1\"\n", ""), Start::System);
    }

    #[test]
    fn nothing_read_is_a_system_start() {
        assert_eq!(decide("", "", ""), Start::System);
        assert_eq!(decide("console=tty0 androidboot.slot_suffix=_a", "", ""), Start::System);
    }

    #[test]
    fn the_bcb_command_is_its_first_field() {
        let mut raw = [0u8; 2048];
        raw[..13].copy_from_slice(b"boot-recovery");
        assert_eq!(bcb_command(&raw), "boot-recovery");
        // Leftovers past the NUL are an earlier, longer command's.
        raw[13] = 0;
        raw[14..19].copy_from_slice(b"oader");
        assert_eq!(bcb_command(&raw), "boot-recovery");
        assert_eq!(bcb_command(&[]), "");
        assert_eq!(bcb_command(&[0xff; 40]), "");
    }

    #[test]
    fn a_word_is_not_read_out_of_a_longer_one() {
        assert_eq!(word("xskyward.tempboot=1", "", "skyward.tempboot"), None);
        assert_eq!(word("skyward.tempboot=1x", "", "skyward.tempboot"), Some("1x"));
        assert_eq!(decide("skyward.tempboot=1x", "", ""), Start::System);
    }
}
