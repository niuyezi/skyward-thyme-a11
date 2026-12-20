//! The first program of a boot ramdisk Skyward was made permanent in,
//! standing where `init` stands.
//!
//! The phone's bootloader hands every start to the installed system
//! (`androidboot.force_normal_boot=1`, a recovery start included), so
//! the stock init alone can never bring the recovery up from the boot
//! partition. This shim reads the start for itself — the mark a
//! temporary image carries, a recovery request the system left in
//! misc, the mode the bootloader named — and hands over to the stock
//! init either way: as it stands for a system start, and past its
//! first stage for a recovery start. Hiding `first_stage_ramdisk`
//! does not do that — proven on thyme 2026-12-12, when a temporary
//! image with the folder dropped still booted the system: with
//! `androidboot.force_normal_boot=1` on the command line (which
//! Xiaomi's bootloader adds to a `fastboot boot` start) the stock
//! first stage recreates the folder, switches root to it, mounts
//! the installed system from the vendor ramdisk's fstab and boots
//! it. The folder is not the decision; the word is, and the word
//! cannot be taken off `/proc/cmdline` — the first stage remounts
//! proc before reading it. So a recovery start here does the
//! first stage's own filesystem setup itself and hands over to the
//! stock init at `selinux_setup`, the step the first stage would
//! have exec'd after skipping the mount in recovery mode.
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

/// The kernel modules a first stage loads in recovery, in list
/// order: one name per line, comments and blanks skipped. The list
/// is `modules.load.recovery` when the ramdisk carries it, else
/// `modules.load` — the choice `LoadKernelModules` makes.
fn module_names(list: &str) -> Vec<&str> {
    list.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect()
}

/// The argument the stock init is handed for a start: none for the
/// system, whose first stage mounts and switches root as stock, and
/// `selinux_setup` for the recovery, past the first stage that
/// `force_normal_boot=1` would turn into a system start.
fn hand_over(start: Start) -> Option<&'static str> {
    match start {
        Start::System => None,
        Start::Recovery(_) => Some("selinux_setup"),
    }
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
    use super::{bcb_command, decide, hand_over};
    use skyward_config::ramdisk;
    use std::ffi::CString;
    use std::fs;
    use std::io::{Read, Write};

    fn c(text: &str) -> CString {
        CString::new(text).expect("no NUL in a path or a word")
    }

    fn mount(source: &str, at: &str, kind: &str) {
        mount_with(source, at, kind, 0, None);
    }

    fn mount_with(source: &str, at: &str, kind: &str, flags: libc::c_ulong, data: Option<&str>) {
        // Already mounted is as good as mounted here; anything else
        // leaves the reads below to fail into a system start. A
        // failure is said in the kernel log either way: a mount that
        // silently did not happen — its folder missing from the
        // ramdisk, say — is a black screen with no other witness.
        let data = data.map(c);
        let rc = unsafe {
            libc::mount(
                c(source).as_ptr(),
                c(at).as_ptr(),
                c(kind).as_ptr(),
                flags,
                data.as_ref().map_or(std::ptr::null(), |d| d.as_ptr().cast()),
            )
        };
        if rc != 0 {
            let errno = std::io::Error::last_os_error();
            if errno.raw_os_error() != Some(libc::EBUSY) {
                kmsg(&format!("mount {kind} on {at} failed: {errno}"));
            }
        }
    }

    fn mknod(path: &str, mode: libc::mode_t, major: u32, minor: u32) {
        unsafe {
            libc::mknod(c(path).as_ptr(), libc::S_IFCHR | mode, libc::makedev(major, minor));
        }
    }

    /// The filesystem setup the stock first stage does before it
    /// execs `selinux_setup`, done here because that exec is made
    /// from here: tmpfs `/dev` with its nodes, proc, sysfs and
    /// selinuxfs, and the staging tmpfs mounts the second stage
    /// expects to find. The mounts stay up across the exec, as they
    /// would across the first stage's own.
    fn first_stage_setup() {
        unsafe {
            libc::umask(0);
            // AID_READPROC, the group the first stage leaves itself in.
            let groups = [3009 as libc::gid_t];
            libc::setgroups(groups.len(), groups.as_ptr());
        }
        // Single-threaded, before any other thread exists. The
        // first stage clears the kernel's environment and sets only
        // PATH; the started-at word it hands the second stage is a
        // boot-clock count, not a placeholder.
        unsafe {
            libc::clearenv();
            std::env::set_var("PATH", "/sbin:/system/sbin:/system/bin:/system/xbin");
            let mut ts: libc::timespec = std::mem::zeroed();
            libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts);
            let ns = ts.tv_sec as i128 * 1_000_000_000 + ts.tv_nsec as i128;
            std::env::set_var("FIRST_STAGE_STARTED_AT", ns.to_string());
        }
        // The devtmpfs the start was read under gives way to the
        // tmpfs the first stage mounts; ueventd populates it.
        unmount("/dev");
        mount_with("tmpfs", "/dev", "tmpfs", libc::MS_NOSUID, Some("mode=0755"));
        for dir in ["/dev/pts", "/dev/socket", "/dev/dm-user"] {
            let _ = fs::create_dir(dir);
        }
        mount("devpts", "/dev/pts", "devpts");
        mount("selinuxfs", "/sys/fs/selinux", "selinuxfs");
        mount_with("tmpfs", "/mnt", "tmpfs", libc::MS_NOEXEC | libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755,uid=0,gid=1000"));
        for dir in ["/mnt/vendor", "/mnt/product"] {
            let _ = fs::create_dir(dir);
        }
        mount_with("tmpfs", "/debug_ramdisk", "tmpfs", libc::MS_NOEXEC | libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755,uid=0,gid=0"));
        // The ramdisk holds no such folder (checked on the A13
        // stock image), so the mount had nowhere to land and failed
        // silently; make the folder first, as the build that packs
        // a second-stage resource would have.
        let _ = fs::create_dir("/second_stage_resources");
        mount_with("tmpfs", "/second_stage_resources", "tmpfs", libc::MS_NOEXEC | libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755,uid=0,gid=0"));
        // Where the first stage keeps the mainline sepolicy for the
        // second stage to find.
        let _ = fs::create_dir("/dev/selinux");
        unsafe { libc::chmod(c("/dev/selinux").as_ptr(), 0o744) };
        mknod("/dev/kmsg", 0o600, 1, 11);
        mknod("/dev/random", 0o666, 1, 8);
        mknod("/dev/urandom", 0o666, 1, 9);
        mknod("/dev/ptmx", 0o666, 5, 2);
        mknod("/dev/null", 0o666, 1, 3);
        // As the first stage leaves them: not for unprivileged eyes.
        unsafe {
            libc::chmod(c("/proc/cmdline").as_ptr(), 0o440);
            libc::chmod(c("/proc/bootconfig").as_ptr(), 0o440);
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

    /// The modules the first stage loads before handing over, from
    /// the vendor ramdisk's list. Skipping them leaves whatever
    /// they drive — display, touch — dark while the recovery runs
    /// blind. A module that refuses is logged and passed over, as
    /// modprobe passes over one already built in.
    fn load_modules() {
        let list = ["/lib/modules/modules.load.recovery", "/lib/modules/modules.load"]
            .iter()
            .find_map(|path| fs::read_to_string(path).ok());
        let Some(list) = list else {
            kmsg("no module list in the ramdisk, loading none");
            return;
        };
        for name in super::module_names(&list) {
            let path = format!("/lib/modules/{name}");
            match fs::File::open(&path) {
                Ok(file) => {
                    use std::os::unix::io::AsRawFd;
                    let rc = unsafe {
                        libc::syscall(libc::SYS_finit_module, file.as_raw_fd(), c("").as_ptr(), 0)
                    };
                    if rc != 0 {
                        kmsg(&format!("module {name} not loaded: {}", std::io::Error::last_os_error()));
                    }
                }
                Err(e) => kmsg(&format!("module {name} not opened: {e}")),
            }
        }
    }

    /// The first stage leaves stdio on /dev/null, then points
    /// stdout and stderr at the kernel log for the exec: stdio
    /// still on the console the kernel handed over is an SELinux
    /// denial waiting for the second stage.
    fn stdio_to_kmsg() {
        unsafe {
            let null = libc::open(c("/dev/null").as_ptr(), libc::O_RDWR);
            if null >= 0 {
                libc::dup2(null, 0);
                libc::dup2(null, 1);
                libc::dup2(null, 2);
                if null > 2 {
                    libc::close(null);
                }
            }
            let kmsg = libc::open(c("/dev/kmsg").as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            if kmsg >= 0 {
                libc::dup2(kmsg, 1);
                libc::dup2(kmsg, 2);
                if kmsg > 2 {
                    libc::close(kmsg);
                }
            }
        }
    }

    pub fn run(args: &[String]) -> libc::c_int {
        mount_with("proc", "/proc", "proc", 0, Some("hidepid=2,gid=3009"));
        mount("sysfs", "/sys", "sysfs");
        mount("devtmpfs", "/dev", "devtmpfs");
        let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
        let bootconfig = fs::read_to_string("/proc/bootconfig").unwrap_or_default();
        let start = decide(&cmdline, &bootconfig, &bcb());
        // A ramdisk rebuilt from a Magisk-patched boot keeps Magisk's init
        // beside the shim at /skyward/magiskinit. The shim reads the start
        // first; for a system start it gives /init back to Magisk's init,
        // which restores the stock init from .backup/init and runs Magisk's
        // own chain untouched. For a recovery start Magisk's init is left
        // out of the way and the first stage is set up here as before.
        let magiskinit = ramdisk::MAGISK_INIT;
        let kept = fs::metadata(format!("/{magiskinit}")).is_ok();
        kmsg(&format!("start read as {start:?}, magisk init {kept}"));
        let over = hand_over(start);
        match over {
            // Past the first stage: set up what it would have, and
            // leave the mounts up for the second stage.
            Some(_) => {
                first_stage_setup();
                load_modules();
                stdio_to_kmsg();
            }
            // A system start: hand the ramdisk root back to Magisk's init
            // when one is kept, else leave the mounts to the stock init.
            None => {
                if kept {
                    let _ = fs::remove_file("/init");
                    if fs::rename(format!("/{magiskinit}"), "/init").is_ok() {
                        let init = c("/init");
                        let mut argv: Vec<CString> = vec![c("/init")];
                        argv.extend(args.iter().map(|a| c(a)));
                        let pointers: Vec<*const libc::c_char> =
                            argv.iter().map(|a| a.as_ptr()).chain([std::ptr::null()]).collect();
                        unsafe {
                            libc::execv(init.as_ptr(), pointers.as_ptr());
                        }
                    }
                    kmsg("magiskinit could not be started; trying the stock init");
                }
                unmount("/dev");
                unmount("/sys");
                unmount("/proc");
            }
        }
        let init = c(&format!("/{}", ramdisk::STOCK_INIT));
        let mut argv: Vec<CString> = vec![c("/system/bin/init")];
        if let Some(word) = over {
            argv.push(c(word));
        }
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
    fn a_recovery_start_is_handed_past_the_first_stage() {
        assert_eq!(hand_over(Start::Recovery("skyward.tempboot=1")), Some("selinux_setup"));
        assert_eq!(hand_over(Start::System), None);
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
    fn a_module_list_is_read_in_order_without_its_comments() {
        assert_eq!(module_names("a.ko\n# note\n\n b.ko \n"), vec!["a.ko", "b.ko"]);
        assert!(module_names("").is_empty());
    }

    #[test]
    fn a_word_is_not_read_out_of_a_longer_one() {
        assert_eq!(word("xskyward.tempboot=1", "", "skyward.tempboot"), None);
        assert_eq!(word("skyward.tempboot=1x", "", "skyward.tempboot"), Some("1x"));
        assert_eq!(decide("skyward.tempboot=1x", "", ""), Start::System);
    }
}
