use anyhow::{bail, ensure, Context, Result};
use procfs::process::{FDTarget, MMapPath, Process};
use skyward_config::Service;
use skyward_programs::loaded;
use skyward_programs::script::{Socket, SocketKind};
use skyward_programs::secure::Started;
use skyward_sys::ueventd;
use skyward_vab::Mounted;
use std::collections::{BTreeSet, HashMap};
use std::ffi::{CStr, CString};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// A program that ends sooner than this after starting waits this long
/// before it is started again.
const RESTART_DELAY: Duration = Duration::from_secs(1);

/// How long a program gets to become what it says it will be.
/// Ten seconds is what a program that will register takes; one that ends
/// at once is restarted by its supervisor either way, and waiting longer
/// only keeps the pages dark (thyme, 2026-12-15).
const READY_TIMEOUT: Duration = Duration::from_secs(10);
const READY_POLL: Duration = Duration::from_millis(100);

/// Where the kernel says the highest capability it knows.
const CAP_LAST_CAP: &str = "/proc/sys/kernel/cap_last_cap";

/// The version of the kernel's capability sets that holds 64 of them.
const CAPABILITY_VERSION_3: u32 = 0x2008_0522;

/// Where init makes the sockets it hands its programs, and what it names
/// the variable that tells a program which of its open files one of them
/// is: this and then the socket's name.
const SOCKETS: &str = "/dev/socket";
const SOCKET_VARIABLE: &str = "ANDROID_SOCKET_";

/// How many callers init has a socket it listens on hold while they wait:
/// as many as the kernel lets it.
const WAITING_CALLERS: libc::c_int = 1 << 30;

/// The variable a program's loader reads the folders of its libraries
/// from.
const LIBRARY_PATH: &str = "LD_LIBRARY_PATH";

/// The linker the installed system's own programs were built with: the
/// runtime's, in the installed system's own runtime bundle, which the
/// recovery opens at /apex/com.android.runtime before any program of the
/// installed system runs.
///
/// A recovery built on a phone's stock boot ramdisk otherwise runs the
/// installed system's programs under the ramdisk's linker at
/// /system/bin/linker64. On this phone that linker is of another bionic
/// build than the installed system's libc: its shared globals put the TLS
/// module table at another place than the libc reads it from, so the
/// first thread a program creates is allocated against a null table and
/// the program ends with SIGSEGV inside `__init_static_tls`. Every
/// service that creates a thread died that way — qseecomd, ssgtzd,
/// keystore2, cnss-daemon, and the hardware directory as soon as it tried
/// to start a lazy service — while the two that never did, the service
/// directory and qrtr-ns, stayed up (thyme, 2026-12-19). The runtime
/// linker takes the program as its first word, `linker64 PROGRAM ARGS`,
/// and loads it with its own build's libc, as the phone's system runs it.
const INSTALLED_LINKER: &str = "/apex/com.android.runtime/bin/linker64";

/// Whether `path` names a program of the installed system's partitions
/// rather than one the recovery's own ramdisk carries at /system.
pub fn installed_program(path: &str) -> bool {
    ["/mnt/system/", "/mnt/system_ext/", "/mnt/product/", "/vendor/", "/odm/"].iter().any(|part| path.starts_with(part))
}

/// A command that runs `path` with `args`: through the installed system's
/// own linker where the program is the installed system's and that linker
/// is there, and directly otherwise. What the program sees as its own
/// name and arguments is the same either way.
pub fn program(path: &str, args: &[String]) -> Command {
    let mut cmd = match installed_program(path) && Path::new(INSTALLED_LINKER).is_file() {
        true => {
            let mut cmd = Command::new(INSTALLED_LINKER);
            cmd.arg(path);
            cmd
        }
        false => Command::new(path),
    };
    cmd.args(args);
    cmd
}

/// Keep each program running, one thread per program: start it, and start
/// it again whenever it exits. They are started in the order they are
/// given, all of them before any is waited on, and the waits share one
/// deadline: a program that needs another up first ends and is started
/// again by its supervisor until it registers, as under init, where
/// waiting for each in turn held the pages dark for the sum of every
/// timeout when several never became ready (thyme, 2026-12-19: six
/// programs, ten seconds each, the panel at 64 seconds). A program
/// still running from an earlier instance
/// of the recovery service is waited on instead of started twice, unless
/// it is one to start anew, which is ended first. A program that runs once
/// is run to its end where it stands in that order. Each runs as the user,
/// in the groups and with the capabilities the phone's own init gives it,
/// with the sockets and the environment init hands it.
///
/// `libraries` is a directory of shared libraries every one of them may
/// need, searched after whatever it names itself.
pub fn start(programs: &[Started], libraries: Option<&Path>) -> Result<()> {
    sockets_folder()?;
    let known = accounts();
    let mut waiting: Vec<Service> = Vec::new();
    for program in programs {
        let (s, who, given) = match readied(program, libraries, &known) {
            Ok(readied) => readied,
            // A program run once that is not there, as one of a script a
            // build this configuration was not made for does not carry,
            // leaves the rest of what the recovery starts alone: only its
            // absence goes to the kernel log.
            Err(e) if program.service.oneshot => {
                skyward_sys::kmsg(&format!("{} not run: {e:#}", program.service.path))?;
                continue;
            }
            Err(e) => return Err(e),
        };
        if s.oneshot {
            let status = to_its_end(&s, &who, &given)?;
            // A program run once is not what the recovery is for: one of
            // the phone's own that ends badly, as one of a script this
            // build does not carry or one that a file its partition lacks
            // stops, must not keep the recovery from the rest of what it
            // starts. Its ending goes to the kernel log either way.
            if status.success() {
                skyward_sys::kmsg(&format!("ran {} {}", s.path, s.args.join(" ")))?;
            } else {
                skyward_sys::kmsg(&format!("{} {} ended: {status}", s.path, s.args.join(" ")))?;
            }
            continue;
        }
        if program.anew {
            end_left(&s)?;
        }
        // A property the program an earlier run of the recovery service
        // started has set says nothing of the one started now, which the
        // programs after it wait for.
        if let Some(property) = s.ready_property.as_ref().filter(|_| running(&s.path).is_none())
            && skyward_sys::prop(property).is_some_and(|value| !value.is_empty())
        {
            skyward_sys::set_prop(property, "")?;
        }
        waiting.push(s.clone());
        let name = Path::new(&s.path).file_name().map_or_else(|| s.path.clone(), |n| n.to_string_lossy().into_owned());
        thread::Builder::new().name(name).spawn(move || supervise(&s, &who, &given)).context("start a supervising thread")?;
    }
    // A program that never becomes ready must not keep the rest, or
    // the pages after them, from starting: what it would have served
    // is missing, and the log says so, where stopping here left a
    // dark panel with nothing said at all. All of them share the one
    // deadline, so the wait is the timeout once, not once per program.
    let until = Instant::now() + READY_TIMEOUT;
    for s in &waiting {
        if let Err(e) = ready(s, until) {
            skyward_sys::kmsg(&format!("{e:#}, and the recovery goes on without it"))?;
        }
    }
    Ok(())
}

/// Run `program` once to its end and give how it ended, as init runs a
/// program one of its scripts has it run before it goes on: however the
/// program ends, init goes on, and so may whoever asks here. It runs as
/// [`start`] runs one, finding its libraries in the folders it names.
pub fn once(program: &Started) -> Result<ExitStatus> {
    sockets_folder()?;
    let (s, who, given) = readied(program, None, &accounts())?;
    to_its_end(&s, &who, &given)
}

/// Make the folder init keeps its sockets in, as init makes it before any
/// program runs. A program that binds a name there itself, as the phone's
/// WLAN daemon does, finds it missing in a recovery that has started no
/// program asking for a socket of its own, and gives up with nothing but
/// "no such file or directory" to say why.
fn sockets_folder() -> Result<()> {
    if let Err(e) = fs::create_dir_all(SOCKETS) {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(e).with_context(|| format!("make {SOCKETS}"));
        }
    }
    fs::set_permissions(SOCKETS, fs::Permissions::from_mode(0o771)).with_context(|| format!("set the mode of {SOCKETS}"))
}

/// The accounts the phone knows, each by its name.
fn accounts() -> HashMap<String, u32> {
    ueventd::accounts(&ueventd::PASSWD_FILES.iter().chain(&ueventd::GROUP_FILES).copied().collect::<Vec<_>>())
}

/// What `program` is started with, worked out before it is: the program
/// itself, which has to be there, with `libraries` after its own, who it
/// runs as and what init hands it.
fn readied(program: &Started, libraries: Option<&Path>, known: &HashMap<String, u32>) -> Result<(Service, Credentials, Given)> {
    let mut s = program.service.clone();
    if !Path::new(&s.path).is_file() {
        bail!("{} is missing; is its partition mounted?", s.path);
    }
    if let Some(dir) = libraries {
        s.libraries.push(dir.to_string_lossy().into_owned());
    }
    let who = Credentials::of(&s, known)?;
    let given = Given::of(program, known)?;
    if who.uid != 0 && carries_capabilities(&s.path)? {
        bring_within_reach(&s)?;
    }
    Ok((s, who, given))
}

/// The attribute the kernel keeps the capabilities of a file's own in.
const FILE_CAPABILITIES: &CStr = c"security.capability";

/// Whether the file at `path` carries capabilities of its own. A program
/// that does and runs as another account than root starts with more than
/// whoever starts it has, and the kernel has its loader take no folders
/// from them: the loader looks in its own alone.
fn carries_capabilities(path: &str) -> Result<bool> {
    let file = CString::new(path).with_context(|| format!("{path} has a zero byte in its name"))?;
    let length = unsafe { libc::getxattr(file.as_ptr(), FILE_CAPABILITIES.as_ptr(), std::ptr::null_mut(), 0) };
    if length >= 0 {
        return Ok(length > 0);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ENODATA) | Some(libc::EOPNOTSUPP) => Ok(false),
        _ => Err(error).with_context(|| format!("read the capabilities {path} carries")),
    }
}

/// Put within the loader's reach the libraries `s` asks for that it finds
/// in none of its own folders: each is copied into the first of them, the
/// recovery's own, from the first folder `s` names that has it, where it
/// would have been found had the loader taken those folders. Copies stay
/// for the recovery's life, and a later start finds them there.
fn bring_within_reach(s: &Service) -> Result<()> {
    let loader: Vec<PathBuf> = loaded::OWN_FOLDERS.iter().map(PathBuf::from).collect();
    let named: Vec<PathBuf> = s.libraries.iter().map(PathBuf::from).collect();
    let own = &loader[0];
    let beyond = loaded::beyond(Path::new(&s.path), &loader, &named, own)?;
    for library in &beyond.elsewhere {
        let put = place(library, own)?;
        skyward_sys::kmsg(&format!("{} is at {} for {}, whose loader takes no folders from the recovery", library.display(), put.display(), s.path))?;
    }
    for name in &beyond.nowhere {
        skyward_sys::kmsg(&format!("{} asks for {name}, which none of its folders has", s.path))?;
    }
    Ok(())
}

/// Copy `library` into `folder` under its own name and give where it is
/// put. It is copied under another name and renamed into place, so a
/// program that has an earlier copy open keeps the one it has.
pub fn place(library: &Path, folder: &Path) -> Result<PathBuf> {
    let to = folder.join(library.file_name().with_context(|| format!("{} names no file", library.display()))?);
    let mut part = to.clone().into_os_string();
    part.push(".part");
    fs::copy(library, &part).with_context(|| format!("copy {} to {}", library.display(), Path::new(&part).display()))?;
    fs::rename(&part, &to).with_context(|| format!("put {} in place", to.display()))?;
    Ok(to)
}

/// Start the program, wait until it ends and give how it ended.
fn to_its_end(s: &Service, who: &Credentials, given: &Given) -> Result<ExitStatus> {
    let handed = given.make()?;
    // What it says is not logged here, so the pipe is not made: a program
    // run once that says enough to fill a pipe nobody reads — a script
    // whose every command is a loader that prints a warning per library —
    // would never end (thyme, 2026-12-19).
    command(s, who, given, &handed, false).stderr(Stdio::null()).status().with_context(|| format!("run {}", s.path))
}

/// What init hands a program as it starts it besides what its line gives
/// it, worked out before the program is started: the sockets it makes for
/// it, each with the user and the group it is given to, and what it sets
/// in its environment.
#[derive(Debug, Clone)]
struct Given {
    sockets: Vec<(Socket, libc::uid_t, libc::gid_t)>,
    environment: Vec<(String, String)>,
}

impl Given {
    /// What `program` is handed, by the names the phone gives its
    /// accounts: a socket that names no user or no group is root's.
    fn of(program: &Started, known: &HashMap<String, u32>) -> Result<Self> {
        let path = &program.service.path;
        let id = |name: &Option<String>| match name {
            Some(name) => ueventd::account(known, name).with_context(|| format!("{path}: the phone has no account named {name}")),
            None => Ok(0),
        };
        let sockets = program.sockets.iter().map(|s| Ok((s.clone(), id(&s.user)?, id(&s.group)?))).collect::<Result<Vec<_>>>()?;
        Ok(Self { sockets, environment: program.environment.clone() })
    }

    /// Make each socket, as init makes them afresh every time it starts
    /// the program, and give each with the variable that names it to the
    /// program: the socket's name, with whatever in it is neither a letter
    /// nor a digit turned into an underscore.
    fn make(&self) -> Result<Vec<(String, OwnedFd)>> {
        let mut handed = Vec::new();
        for (socket, uid, gid) in &self.sockets {
            let name: String = socket.name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
            handed.push((format!("{SOCKET_VARIABLE}{name}"), make_socket(socket, *uid, *gid)?));
        }
        Ok(handed)
    }
}

/// Make the socket under [`SOCKETS`] as init makes it: in the place of one
/// of its name left there, bound to its name, given to its user and its
/// group with its mode, and listening only where its line says so, a
/// program otherwise listening on it itself.
fn make_socket(socket: &Socket, uid: libc::uid_t, gid: libc::gid_t) -> Result<OwnedFd> {
    let path = Path::new(SOCKETS).join(&socket.name);
    let kind = match socket.kind {
        SocketKind::Stream => libc::SOCK_STREAM,
        SocketKind::Dgram => libc::SOCK_DGRAM,
        SocketKind::Seqpacket => libc::SOCK_SEQPACKET,
    };
    let done = |r: libc::c_int, what: &str| match r {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()).with_context(|| format!("{what} the socket {}", path.display())),
    };
    let fd = unsafe { libc::socket(libc::AF_UNIX, kind | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error()).with_context(|| format!("make the socket {}", path.display()));
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("take away the {} left there", path.display())),
    }
    if socket.passcred {
        let on: libc::c_int = 1;
        let size = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        done(unsafe { libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PASSCRED, (&on as *const libc::c_int).cast(), size) }, "have each peer's credentials come over")?;
    }
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let name = path.as_os_str().as_bytes();
    // The name ends in a zero byte, which the address is already full of.
    ensure!(name.len() < address.sun_path.len(), "{} is too long a name for a socket", path.display());
    for (to, from) in address.sun_path.iter_mut().zip(name) {
        *to = *from as libc::c_char;
    }
    let size = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
    done(unsafe { libc::bind(fd.as_raw_fd(), (&address as *const libc::sockaddr_un).cast(), size) }, "bind")?;
    std::os::unix::fs::lchown(&path, Some(uid), Some(gid)).with_context(|| format!("give the socket {} to {uid}:{gid}", path.display()))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(socket.mode)).with_context(|| format!("give the socket {} the mode {:o}", path.display(), socket.mode))?;
    if socket.listen {
        done(unsafe { libc::listen(fd.as_raw_fd(), WAITING_CALLERS) }, "listen on")?;
    }
    Ok(fd)
}

/// End the program an earlier run of the recovery service left running,
/// and wait until the service it was ready with is gone from the service
/// directory, so that waiting for the one started next waits for that one.
fn end_left(s: &Service) -> Result<()> {
    let Some(pid) = running(&s.path) else { return Ok(()) };
    if unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) } != 0 {
        let e = io::Error::last_os_error();
        // It ended between being found and being told to.
        if e.raw_os_error() != Some(libc::ESRCH) {
            return Err(e).with_context(|| format!("end {}, pid {pid}, left by an earlier recovery service", s.path));
        }
    }
    wait_for(pid)?;
    let until = Instant::now() + READY_TIMEOUT;
    while s.ready_service.as_deref().is_some_and(registered) {
        ensure!(Instant::now() < until, "{}, pid {pid}, is ended and still registered {} seconds on", s.path, READY_TIMEOUT.as_secs());
        thread::sleep(READY_POLL);
    }
    skyward_sys::kmsg(&format!("{}: pid {pid}, left by an earlier recovery service, ended to be started anew", s.path))
}

/// Who a program runs as and what of root's it keeps, as the phone's own
/// init has it run, worked out before it is started: between the fork and
/// the exec nothing may be looked up.
#[derive(Debug, Clone)]
struct Credentials {
    uid: libc::uid_t,
    gid: libc::gid_t,
    /// The other groups it is in.
    groups: Vec<libc::gid_t>,
    kept: Option<Kept>,
}

/// The capabilities a program keeps, as masks.
#[derive(Debug, Clone, Copy)]
struct Kept {
    mask: u64,
    /// Those and the right to drop the others for good, which goes once
    /// they are dropped.
    dropping: u64,
    /// The highest capability the kernel knows.
    last: u32,
}

impl Credentials {
    /// Who `s` runs as, by the names the phone gives its accounts: root,
    /// in no other group, keeping all of root's, where it names none.
    fn of(s: &Service, known: &HashMap<String, u32>) -> Result<Self> {
        let id = |name: &String| ueventd::account(known, name).with_context(|| format!("{}: the phone has no account named {name}", s.path));
        let uid = s.user.as_ref().map(id).transpose()?.unwrap_or(0);
        let mut groups = s.groups.iter().map(id).collect::<Result<Vec<_>>>()?;
        let gid = if groups.is_empty() { 0 } else { groups.remove(0) };
        let kept = if s.capabilities.is_empty() {
            None
        } else {
            let bit = |name: &str| skyward_config::capability(name).map(|n| 1u64 << n).with_context(|| format!("{}: {name} is not a capability", s.path));
            let mask = s.capabilities.iter().try_fold(0, |mask, c| bit(c).map(|b| mask | b))?;
            let last = fs::read_to_string(CAP_LAST_CAP).with_context(|| format!("read {CAP_LAST_CAP}"))?;
            let last = last.trim().parse().with_context(|| format!("read the number in {CAP_LAST_CAP}"))?;
            Some(Kept { mask, dropping: mask | bit("SETPCAP")?, last })
        };
        Ok(Self { uid, gid, groups, kept })
    }

    /// Become who the program runs as, in the child about to run it, as
    /// init does: take its groups and its user, keeping the capabilities
    /// through the change where it keeps some, then drop every other one
    /// for good and hand those it keeps on through the exec.
    fn take_on(&self) -> io::Result<()> {
        let done = |r: libc::c_int| if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) };
        let prctl = |option: libc::c_int, a: libc::c_ulong, b: libc::c_ulong| done(unsafe { libc::prctl(option, a, b, 0 as libc::c_ulong, 0 as libc::c_ulong) });
        if self.kept.is_some() {
            prctl(libc::PR_SET_KEEPCAPS, 1, 0)?;
        }
        done(unsafe { libc::setgroups(self.groups.len(), self.groups.as_ptr()) })?;
        done(unsafe { libc::setresgid(self.gid, self.gid, self.gid) })?;
        done(unsafe { libc::setresuid(self.uid, self.uid, self.uid) })?;
        let Some(kept) = self.kept else { return Ok(()) };
        set_capabilities(kept.dropping)?;
        for cap in (0..=kept.last).filter(|c| kept.mask & 1 << c == 0) {
            prctl(libc::PR_CAPBSET_DROP, cap.into(), 0)?;
        }
        set_capabilities(kept.mask)?;
        for cap in (0..=kept.last).filter(|c| kept.mask & 1 << c != 0) {
            prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong, cap.into())?;
        }
        Ok(())
    }
}

/// Make `mask` the capabilities the process has, may take up and hands on.
fn set_capabilities(mask: u64) -> io::Result<()> {
    #[repr(C)]
    struct Header {
        version: u32,
        pid: libc::c_int,
    }
    #[repr(C)]
    struct Sets {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    let header = Header { version: CAPABILITY_VERSION_3, pid: 0 };
    let half = |bits: u32| Sets { effective: bits, permitted: bits, inheritable: bits };
    let sets = [half(mask as u32), half((mask >> 32) as u32)];
    if unsafe { libc::syscall(libc::SYS_capset, &header, sets.as_ptr()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Wait until the program has what it says it will be ready with, or
/// `until` passes.
fn ready(s: &Service, until: Instant) -> Result<()> {
    let waited_on = match (&s.ready_property, &s.ready_service, &s.ready_hardware_service) {
        (Some(p), _, _) => format!("set no {p}"),
        (_, Some(n), _) => format!("registered no {n}"),
        (_, _, Some(n)) => format!("registered no {n}"),
        _ => return Ok(()),
    };
    loop {
        if let Some(name) = &s.ready_property
            && skyward_sys::prop(name).is_some_and(|v| !v.is_empty())
        {
            return Ok(());
        }
        // Either directory may itself be starting again, and until it
        // answers nothing can be looked up in it.
        if let Some(name) = &s.ready_service
            && registered(name)
        {
            return Ok(());
        }
        if let Some(name) = &s.ready_hardware_service
            && registered_hardware(name)
        {
            return Ok(());
        }
        if Instant::now() >= until {
            bail!("{} {waited_on} in {} seconds", s.path, READY_TIMEOUT.as_secs());
        }
        thread::sleep(READY_POLL);
    }
}

fn supervise(service: &Service, who: &Credentials, given: &Given) {
    let mut s = service.clone();
    let mut alternate = false;
    let mut starts: u32 = 0;
    while keeping() {
        let started = Instant::now();
        let (ended, started_here) = match running(&s.path) {
            Some(pid) => (wait_for(pid).map(|()| format!("pid {pid}, left by an earlier recovery service, exited")), false),
            None => (run(&s, who, given, starts == 0, alternate), true),
        };
        starts = starts.saturating_add(1);
        let line = match ended {
            Ok(how) => format!("{}: {how}", s.path),
            Err(e) => format!("{}: {e:#}", s.path),
        };
        let _ = skyward_sys::kmsg(&line);
        // A program that ends as it starts may have loaded the installed
        // system's shared libraries beside the older libc++ the bundle
        // of the vendor interface carries, which ends it at the loader:
        // the system's liblog asks the newer libc++ for a symbol the
        // older one lacks (thyme's A17 port over a vndk 30 vendor,
        // 2026-12-22). Where the recovery's own shared libraries are in
        // its list, that set is tried next, without the installed
        // system's: the bundle's libraries and the recovery's own are
        // of one generation and load together.
        if started_here && !alternate && started.elapsed() < RESTART_DELAY {
            let own: Vec<String> = s.libraries.iter().filter(|l| !l.starts_with("/mnt/system")).cloned().collect();
            if own.len() != s.libraries.len() && own.iter().any(|l| l == "/system/lib64") {
                s.libraries = own;
                alternate = true;
                let _ = skyward_sys::kmsg(&format!("{} is started on the recovery's own shared libraries from now on", s.path));
            }
        }
        if started.elapsed() < RESTART_DELAY {
            thread::sleep(RESTART_DELAY);
        }
    }
}

/// How many lines a program's first start says on stderr that are logged
/// as they are written.
const STDERR_HEAD: usize = 8;

/// How many of the last lines a program says on stderr before it ends are
/// logged once it has ended.
const STDERR_TAIL: usize = 24;

/// Start the program and wait for it to end. `first` is whether this is
/// the program's first start under its supervisor.
fn run(s: &Service, who: &Credentials, given: &Given, first: bool, own_loader: bool) -> Result<String> {
    let handed = given.make()?;
    let mut child = command(s, who, given, &handed, own_loader).spawn().with_context(|| format!("start {}", s.path))?;
    // What a program says as it ends is the only word of why: a loader
    // that cannot find a symbol says so on stderr and nowhere else, and
    // discarding it left a crash loop with no reason in any log. The
    // pipe is drained to its end: a reader that stopped after twenty
    // lines closed the pipe, and a program with more to say — the
    // hardware directory and the key store each print a loader warning
    // per library, well past twenty — was killed by SIGPIPE on the next
    // write, again and again, and never registered (thyme, 2026-12-19:
    // every start ended after exactly twenty warnings).
    //
    // The first lines of a start are those loader warnings, the same on
    // every start of a program that died as it started; what a program
    // says before it ends — the reason it stops, or a loader error after
    // the warnings — is at the end. So only the first few lines of a
    // program's first start are logged as they are written, and the last
    // lines it says before it ends are logged once it has ended. A start
    // after the first logs only the tail: its head was said already.
    let reader = child.stderr.take().map(|stderr| {
        let name = s.path.clone();
        let head = if first { STDERR_HEAD } else { 0 };
        thread::spawn(move || -> Vec<String> {
            use std::io::BufRead;
            let mut last: std::collections::VecDeque<(usize, String)> = std::collections::VecDeque::with_capacity(STDERR_TAIL + 1);
            let mut seen: usize = 0;
            let mut pipe = std::io::BufReader::new(stderr);
            let mut raw = Vec::new();
            // Read to the end whatever the program writes, bytes that are
            // not text included: a line let through as an error would stop
            // the reading and close the pipe on the next write.
            while pipe.read_until(b'\n', &mut raw).is_ok_and(|n| n > 0) {
                let line = String::from_utf8_lossy(&raw);
                let line = line.trim_end_matches(['\r', '\n']).to_string();
                raw.clear();
                if seen < head {
                    let _ = skyward_sys::kmsg(&format!("{name}: {line}"));
                } else {
                    if last.len() == STDERR_TAIL {
                        last.pop_front();
                    }
                    last.push_back((seen, line));
                }
                seen += 1;
            }
            let end = seen;
            let tail: Vec<(usize, String)> = last.into_iter().filter(|(at, _)| *at >= head).collect();
            let Some(first_kept) = tail.first().map(|(at, _)| *at) else { return Vec::new() };
            let mut out = Vec::new();
            if first_kept > head && end > head {
                out.push(format!("{name}: {} lines between are not logged; the last {} it said follow", first_kept - head, tail.len()));
            }
            out.extend(tail.into_iter().map(|(_, line)| format!("{name}: {line}")));
            out
        })
    });
    // The program has its sockets now, and as init does, the recovery
    // keeps none of them open itself.
    drop(handed);
    let status = child.wait().context("wait for it")?;
    // The child has ended, so its end of the pipe is closed and the
    // reader finishes; what the program said last is in the log before
    // the line that says it ended.
    if let Some(reader) = reader
        && let Ok(lines) = reader.join()
    {
        for line in lines {
            let _ = skyward_sys::kmsg(&line);
        }
    }
    Ok(format!("pid {} ended: {status}", child.id()))
}

/// The program as it is started: with what it is given, from the top of the
/// tree, reading and writing nothing of the recovery's, with the
/// environment init sets it and each of the sockets in `handed` under the
/// variable that names it, finding its libraries where it names them, and
/// as `who`. Where init sets it folders of libraries of its own, they are
/// searched after those it is given here.
fn command(s: &Service, who: &Credentials, given: &Given, handed: &[(String, OwnedFd)], own_loader: bool) -> Command {
    let mut cmd = match own_loader {
        true => {
            let mut direct = Command::new(&s.path);
            direct.args(&s.args);
            direct
        }
        false => program(&s.path, &s.args),
    };
    cmd.current_dir("/").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut libraries = s.libraries.clone();
    for (name, value) in &given.environment {
        match name == LIBRARY_PATH {
            true => libraries.push(value.clone()),
            false => {
                cmd.env(name, value);
            }
        }
    }
    if !libraries.is_empty() {
        cmd.env(LIBRARY_PATH, libraries.join(":"));
    }
    for (variable, socket) in handed {
        cmd.env(variable, socket.as_raw_fd().to_string());
    }
    let who = who.clone();
    let sockets: Vec<RawFd> = handed.iter().map(|(_, socket)| socket.as_raw_fd()).collect();
    // Only system calls run between the fork and the exec, on what was
    // worked out before it. The sockets are open in the recovery so that
    // no other program it starts gets them, and in the program about to
    // run they have to stay open through the exec.
    unsafe {
        cmd.pre_exec(move || {
            for socket in &sockets {
                if libc::fcntl(*socket, libc::F_SETFD, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            who.take_on()
        })
    };
    cmd
}

/// Whether the recovery is still to start its programs again. Turned off
/// before an install: the slot's partitions have to come off whole for a
/// package to remake them, and a program started again — its supervisor
/// brings one back within moments of its ending — would hold the partition
/// its program runs from before it can come off.
static KEEPING: AtomicBool = AtomicBool::new(true);

/// Stop the recovery's programs from being started again. The ones running
/// are ended by [`stop_holding`]; their supervisors end with this rather
/// than start them afresh. Nothing asks for them again until the recovery
/// starts over.
pub fn stop_keeping() {
    KEEPING.store(false, Ordering::SeqCst);
}

/// Whether a program of the recovery's is still to be kept running.
fn keeping() -> bool {
    KEEPING.load(Ordering::SeqCst)
}

/// Stop every process that holds a file on any of `points`, handing back
/// what was ended, so that the partitions they are on can come off whole.
///
/// A package whose script remakes the slot's dynamic partitions asks for
/// their device-mapper devices by name, and a device that any process still
/// holds open cannot be removed: the mount comes off lazily, the device
/// stays open, and the package stops partway with the system half written —
/// `system_a busy`, in the updater's words.
///
/// Every process is looked at, not only the programs this recovery starts
/// as services: the service directory's own program, `servicemanager`, runs
/// from the installed system as well and holds it just as well (thyme,
/// 2026-12-21: the first try ended the services and left that one holding
/// `system_a`).
pub fn stop_holding(points: &[PathBuf]) -> Result<Vec<String>> {
    let me = std::process::id();
    let mut ended = Vec::new();
    for entry in fs::read_dir("/proc").context("read /proc")?.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        // init, and this recovery itself, which runs from the ramdisk and
        // holds none of the slot's partitions.
        if pid <= 1 || pid == me {
            continue;
        }
        if !holds(pid, points)? {
            continue;
        }
        let what = fs::read_link(entry.path().join("exe")).map(|p| p.display().to_string()).unwrap_or_else(|_| format!("pid {pid}"));
        if unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) } != 0 {
            let e = io::Error::last_os_error();
            // It ended between being found and being told to.
            if e.raw_os_error() != Some(libc::ESRCH) {
                return Err(e).with_context(|| format!("end {what}, pid {pid}"));
            }
        }
        wait_for(pid)?;
        let _ = skyward_sys::kmsg(&format!("{what}: pid {pid} ended so the slot's partitions can come off"));
        ended.push(what);
    }
    Ok(ended)
}

/// Whether the process `pid` has a file mapped or open on any of `points`.
fn holds(pid: u32, points: &[PathBuf]) -> Result<bool> {
    // A program between restarts has ended, and one that ends between being
    // found and being read holds nothing.
    let Ok(process) = Process::new(pid as i32) else { return Ok(false) };
    let on = |path: &Path| points.iter().any(|point| path.starts_with(point));
    for map in process.maps().with_context(|| format!("read the mappings of process {pid}"))? {
        if let MMapPath::Path(p) = map.pathname {
            if on(&p) {
                return Ok(true);
            }
        }
    }
    for fd in process.fd().with_context(|| format!("read the files process {pid} has open"))? {
        if let FDTarget::Path(p) = fd.with_context(|| format!("read a file process {pid} has open"))?.target {
            if on(&p) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Lock in memory every file the running programs have mapped or open on
/// the `mounted` partitions, so they keep working once those partitions
/// are written over, and give the mount points the files are on. The
/// locked mappings stay for the rest of the recovery's life.
pub fn pin(services: &[Service], mounted: &[Mounted]) -> Result<Vec<PathBuf>> {
    let mut files = BTreeSet::new();
    // A program run once has ended, and one between restarts has nothing in
    // memory to keep either.
    for s in services.iter().filter(|s| !s.oneshot) {
        let Some(pid) = running(&s.path) else { continue };
        let process = Process::new(pid as i32).with_context(|| format!("open process {pid}"))?;
        for map in process.maps().with_context(|| format!("read the mappings of {}", s.path))? {
            if let MMapPath::Path(p) = map.pathname {
                files.insert(p);
            }
        }
        for fd in process.fd().with_context(|| format!("read the files {} has open", s.path))? {
            if let FDTarget::Path(p) = fd.with_context(|| format!("read a file {} has open", s.path))?.target {
                files.insert(p);
            }
        }
    }
    let mut busy: Vec<PathBuf> = Vec::new();
    for file in files {
        let Some(m) = mounted.iter().find(|m| file.starts_with(&m.mount_point)) else { continue };
        if !fs::metadata(&file).with_context(|| format!("stat {}", file.display()))?.is_file() {
            continue;
        }
        lock(&file)?;
        let _ = skyward_sys::kmsg(&format!("kept {} in memory", file.display()));
        if !busy.contains(&m.mount_point) {
            busy.push(m.mount_point.clone());
        }
    }
    Ok(busy)
}

/// Map `path` whole and lock the mapping: its pages then stay in memory
/// for every process that maps the file.
fn lock(path: &Path) -> Result<()> {
    let file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let len = file.metadata().with_context(|| format!("stat {}", path.display()))?.len() as usize;
    if len == 0 {
        return Ok(());
    }
    let at = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, file.as_raw_fd(), 0) };
    if at == libc::MAP_FAILED {
        return Err(io::Error::last_os_error()).with_context(|| format!("map {}", path.display()));
    }
    if unsafe { libc::mlock(at, len) } != 0 {
        return Err(io::Error::last_os_error()).with_context(|| format!("lock {} in memory", path.display()));
    }
    Ok(())
}

/// Whether a service has registered. The service directory may itself be
/// starting again, and until it answers nothing is registered as far as
/// anyone can tell.
pub fn registered(name: &str) -> bool {
    match skyward_binder::driver::Binder::open() {
        Ok(binder) => matches!(skyward_binder::service::find(&binder, name), Ok(Some(_))),
        Err(_) => false,
    }
}

/// Whether a hardware service of the older kind has registered with the
/// directory its kind uses. It is named as the interface and then which of
/// them it is.
pub fn registered_hardware(name: &str) -> bool {
    let Some((interface, instance)) = name.rsplit_once('/') else { return false };
    match skyward_binder::driver::Binder::hardware() {
        Ok(binder) => matches!(skyward_binder::hidl::find(&binder, interface, instance), Ok(Some(_))),
        Err(_) => false,
    }
}

/// Whether the service directory takes calls. What it is asked about does
/// not matter; that it answers does.
pub fn reachable() -> bool {
    match skyward_binder::driver::Binder::open() {
        Ok(binder) => skyward_binder::service::find(&binder, "android.os.IServiceManager").is_ok(),
        Err(_) => false,
    }
}

/// A process already running `path`: the program itself, or the installed
/// system's linker carrying it as `linker64 PROGRAM ...`.
pub fn running(path: &str) -> Option<u32> {
    fs::read_dir("/proc").ok()?.flatten().find_map(|e| {
        let pid: u32 = e.file_name().to_str()?.parse().ok()?;
        runs(&e.path(), path).then_some(pid)
    })
}

/// Whether the process whose `/proc` entry is `entry` runs `path`.
fn runs(entry: &Path, path: &str) -> bool {
    if fs::read_link(entry.join("exe")).is_ok_and(|exe| exe == Path::new(path)) {
        return true;
    }
    let Ok(raw) = fs::read(entry.join("cmdline")) else { return false };
    let mut words = raw.split(|b| *b == 0);
    // Through the installed system's own linker: `linker64 PROGRAM ...`.
    words.next() == Some(INSTALLED_LINKER.as_bytes()) && words.next() == Some(path.as_bytes())
}

/// Wait for a process that is not our child to exit.
fn wait_for(pid: u32) -> Result<()> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        let e = io::Error::last_os_error();
        // It exited between being found and being opened.
        if e.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        return Err(e).context("open a pidfd");
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    let mut pfd = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    loop {
        if unsafe { libc::poll(&mut pfd, 1, -1) } >= 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e).context("wait on the pidfd");
        }
    }
}
