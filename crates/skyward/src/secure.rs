//! What the phone's own secure services need before they will run inside a
//! recovery: the libraries their partitions were built against, and a
//! service directory that knows the phone describes them.

use anyhow::{ensure, Context, Result};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Where a phone keeps the bundles of shared libraries its own partitions
/// were built against.
const BUNDLE_DIRS: [&str; 4] = ["/mnt/system_ext/apex", "/mnt/system/system/apex", "/mnt/product/apex", "/vendor/apex"];

/// The file inside a bundle that holds its filesystem. It is stored whole,
/// so the bundle can be opened where it lies.
const BUNDLE_IMAGE: &str = "apex_payload.img";

/// Where Android opens its bundles, and the directory of 64-bit libraries
/// inside one.
const BUNDLE_MOUNT: &str = "/apex";
const BUNDLE_LIBS: &str = "lib64";

/// Where the recovery opens the bundles from: copies in its own memory, not
/// the files on the slot's partitions where they lie.
///
/// A loop device holds the file it is opened from for as long as it is
/// pointed at it, and a file on one of the slot's partitions keeps that
/// partition's device-mapper device open. A package that remakes those
/// partitions — `remove_all_groups`, then add and resize — asks the kernel
/// to remove the devices by name, and one whose partition a loop is holding
/// a file on cannot be removed (thyme, 2026-12-21: `DM_DEV_REMOVE failed
/// for [system_a]: Device or resource busy`, however many of the phone's
/// programs were ended first). The loop reads a copy instead, and the
/// partition comes off whole.
const BUNDLE_COPIES: &str = "/tmp/apex";

/// Which build of the vendor interface the phone's own partitions were
/// made for.
const VENDOR_INTERFACE: &str = "ro.vndk.version";

/// Where a recovery looks for the descriptions of the services the running
/// system carries, and the one the recovery writes there of the phone's
/// own.
const RECOVERY_DESCRIPTIONS: &str = "/system/etc/vintf/manifest";
const PHONE_DESCRIPTION: &str = "phone.xml";

/// The name init knows the service directory by, and the program it runs.
const DIRECTORY_SERVICE: &str = "servicemanager";
const DIRECTORY_PROGRAM: &str = "/system/bin/servicemanager";

/// The same directory as the installed system carries it, taken before
/// the recovery's own where it is there, for the reason
/// [`directory_program`] gives.
const INSTALLED_DIRECTORY_PROGRAM: &str = "/mnt/system/system/bin/servicemanager";

/// The folders the directory finds its libraries in: the installed
/// system's, whose build the directory taken from there was made with.
const DIRECTORY_LIBRARIES: [&str; 3] = [
    "/mnt/system/system/lib64/bootstrap",
    "/mnt/system/system/lib64",
    "/mnt/system_ext/lib64",
];

/// Which service directory to start, from whether the installed
/// system's own is there. A directory and the libraries it loads are
/// one build's: thyme's stock Android 13 ramdisk carries a directory
/// that asks the installed system's libvintf for a symbol that build
/// does not carry, so it ended at once, again and again, and nothing
/// could register (2026-12-18). The installed system's own directory
/// on its own libraries is the matched pair; the recovery's is only
/// for a phone whose installed system carries none where it is mounted.
fn directory_program(installed: bool) -> &'static str {
    if installed { INSTALLED_DIRECTORY_PROGRAM } else { DIRECTORY_PROGRAM }
}

/// The directory already running, whichever of the two it is.
fn running_directory() -> Option<u32> {
    crate::services::running(INSTALLED_DIRECTORY_PROGRAM).or_else(|| crate::services::running(DIRECTORY_PROGRAM))
}

/// Where init says which process each of its services runs as, one
/// property per service, the service's name following this.
const SERVICE_PIDS: &str = "init.svc_debug_pid.";

/// How long a service init starts again may take to register again.
const REGISTER_TIMEOUT: Duration = Duration::from_secs(10);

/// How long init may take to see a service it stopped gone.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// The loader a program built to run before anything is mounted asks for,
/// and where the installed system keeps the one it was built for: in the
/// bundle that carries the rest of its own runtime.
const EARLY_LOADER: &str = "/system/bin/bootstrap/linker64";
const RUNTIME_BUNDLE: &str = "com.android.runtime";

/// The bundle that carries the installed system's text libraries.
const TEXT_BUNDLE: &str = "com.android.i18n";
const BUNDLE_LOADER: &str = "bin/linker64";

/// Which programs may register which hardware services, and where the
/// directory for those services looks for that.
const SERVICE_LABELS: &str = "/mnt/system/system/etc/selinux/plat_hwservice_contexts";
const RECOVERY_LABELS: &str = "/system/etc/selinux";

/// The driver the phone's hardware services talk over, as they expect to
/// find it and as a recovery has it.
const HARDWARE_DRIVER: &str = "/dev/hwbinder";
const HARDWARE_DRIVER_NODE: &str = "/dev/binderfs/hwbinder";

/// The directory for those services is itself one of them, and it turns
/// itself off when the running system does not describe it.
const HARDWARE_DIRECTORY: &str = "android.hidl.manager@1.2::IServiceManager/default";

/// What says the directory is off. It is read by the services, and in a
/// recovery there is nothing else to set it.
const DIRECTORY_OFF: &str = "hwservicemanager.disabled";

/// Where a recovery is given the descriptions of the services the running
/// system carries. A recovery has no framework of its own, so this is read
/// as the framework's description of what it offers.
const RECOVERY_MANIFEST: &str = "/system/etc/vintf/manifest.xml";

/// What the directory for the phone's hardware services of the older kind
/// needs before it will run inside a recovery. The program is the installed
/// system's own: it is built to run before any partition is mounted, so it
/// asks for a loader under a name a recovery does not carry; it decides what
/// may register from labels a recovery does not carry either; and it reads
/// the driver under a name that a recovery, which has the driver's own
/// filesystem, does not have.
///
/// `wanted` names the hardware services that will be asked for.
pub fn prepare_hardware_directory(wanted: &[String]) -> Result<()> {
    // A loader and the lowest libraries are built together and agree
    // between them on how a program's own storage is laid out, so the
    // installed system's programs are loaded by the installed system's
    // loader rather than by the older one a recovery carries.
    let loader = Path::new(EARLY_LOADER);
    let from = bundle(RUNTIME_BUNDLE)?
        .map(|at| at.join(BUNDLE_LOADER))
        .filter(|p| p.is_file())
        .with_context(|| format!("the installed system carries no {RUNTIME_BUNDLE}, which holds the loader its own programs ask for"))?;
    let dir = loader.parent().expect("the loader is in a directory");
    fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
    // Made under the recovery's own umask the folder is root's alone, and
    // the programs that ask for this loader run as the users their init
    // scripts name: as the system's own folder is, it is open to all.
    fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .with_context(|| format!("open {} to every user", dir.display()))?;
    if loader.exists() {
        fs::remove_file(loader).with_context(|| format!("take away {}", loader.display()))?;
    }
    std::os::unix::fs::symlink(&from, loader).with_context(|| format!("point {} at {}", loader.display(), from.display()))?;
    let driver = Path::new(HARDWARE_DRIVER);
    if !driver.exists() {
        std::os::unix::fs::symlink(HARDWARE_DRIVER_NODE, driver)
            .with_context(|| format!("point {HARDWARE_DRIVER} at {HARDWARE_DRIVER_NODE}"))?;
    }
    // The system's own init opens the driver to every program, as it does
    // /dev/binder; a recovery's, which uses none of it, leaves it root's
    // alone, and the directory and the services that register with it run
    // as the users their init scripts name.
    fs::set_permissions(driver, std::os::unix::fs::PermissionsExt::from_mode(0o666))
        .with_context(|| format!("open {HARDWARE_DRIVER} to every program"))?;
    let from = Path::new(SERVICE_LABELS);
    let into = Path::new(RECOVERY_LABELS).join(from.file_name().expect("a named file"));
    fs::create_dir_all(RECOVERY_LABELS).with_context(|| format!("make {RECOVERY_LABELS}"))?;
    // The directory reads both of these as the user its init script names,
    // and what the recovery makes under its own umask is root's alone: they
    // are given the modes the system's own copies have.
    fs::set_permissions(RECOVERY_LABELS, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .with_context(|| format!("open {RECOVERY_LABELS} to every user"))?;
    fs::copy(from, &into).with_context(|| format!("copy {} to {}", from.display(), into.display()))?;
    fs::write(RECOVERY_MANIFEST, describe_hardware(wanted)?).with_context(|| format!("write {RECOVERY_MANIFEST}"))?;
    fs::set_permissions(RECOVERY_MANIFEST, std::os::unix::fs::PermissionsExt::from_mode(0o644))
        .with_context(|| format!("let every user read {RECOVERY_MANIFEST}"))?;
    // The directory turns itself off when it cannot find its own
    // description, and a run of it before this was written may have left
    // that behind.
    skyward_sys::set_prop(DIRECTORY_OFF, "false")?;
    Ok(())
}

/// The description a recovery offers of the hardware services that will be
/// asked for, and of the directory they are asked of. Each is named as the
/// package it is in and the rest of its name, which is how a description
/// holds the two.
fn describe_hardware(wanted: &[String]) -> Result<String> {
    let mut out = String::from("<manifest version=\"1.0\" type=\"framework\">\n");
    for name in std::iter::once(HARDWARE_DIRECTORY).chain(wanted.iter().map(String::as_str)) {
        let (package, rest) = name
            .split_once('@')
            .with_context(|| format!("{name} does not read as a hardware service's name"))?;
        out.push_str("    <hal format=\"hidl\">\n");
        out.push_str(&format!("        <name>{package}</name>\n"));
        out.push_str("        <transport>hwbinder</transport>\n");
        out.push_str(&format!("        <fqname>@{rest}</fqname>\n"));
        out.push_str("    </hal>\n");
    }
    out.push_str("</manifest>\n");
    Ok(out)
}

/// Open the bundle of libraries the phone's own partitions were built
/// against and give the directory they are in. A phone whose partitions
/// need no bundle has none to open.
pub fn libraries() -> Result<Option<PathBuf>> {
    // A phone names its bundle by the version its vendor interface says,
    // or by "current" alone: the installed system's own init resolves
    // that name to the same bundle, and a phone that carries only the
    // one name has its bundle under it. The version is read from the
    // installed system's own properties: the ones this recovery runs
    // with are the base image's, which is another phone's, and they
    // name another bundle than the one the installed system opens.
    let mut names: Vec<String> = Vec::new();
    if let Some(version) = installed_vendor_version() {
        names.push(format!("com.android.vndk.v{version}"));
    }
    names.push("com.android.vndk.current".to_string());
    // The bundle of text libraries is opened beside it: a program of
    // the installed system may ask for one of them through another of
    // its libraries, as the key store's database library does, and
    // where the bundle is not open that program does not start at all
    // (thyme, 2026-12-18). A phone that carries none is left as it is.
    if let Err(e) = bundle(TEXT_BUNDLE) {
        skyward_sys::kmsg(&format!("the {TEXT_BUNDLE} bundle is not opened: {e:#}"))?;
    }
    for name in names {
        if let Some(at) = bundle(&name)? {
            return Ok(Some(at.join(BUNDLE_LIBS)));
        }
    }
    Ok(None)
}

/// The version of the vendor interface the installed system names in its
/// own properties, in init's order.
fn installed_vendor_version() -> Option<String> {
    const FILES: [&str; 6] = [
        "/vendor/default.prop",
        "/vendor/build.prop",
        "/mnt/system/system/build.prop",
        "/mnt/system/system_ext/etc/build.prop",
        "/mnt/product/etc/build.prop",
        "/odm/etc/build.prop",
    ];
    let wanted = format!("{VENDOR_INTERFACE}=");
    for file in FILES {
        let Ok(text) = fs::read_to_string(file) else { continue };
        for line in text.lines() {
            if let Some(version) = line.trim().strip_prefix(&wanted) {
                let version = version.trim();
                if !version.is_empty() {
                    return Some(version.to_string());
                }
            }
        }
    }
    None
}

/// Open the bundle of this name where it lies, and give where it is. A
/// bundle the phone does not carry gives nothing; one already open is left
/// as it is.
fn bundle(name: &str) -> Result<Option<PathBuf>> {
    let at = Path::new(BUNDLE_MOUNT).join(name);
    if skyward_block::mount::is_mount_point(&at)? {
        return Ok(Some(at));
    }
    let Some(file) = BUNDLE_DIRS.iter().map(|d| Path::new(d).join(format!("{name}.apex"))).find(|p| p.is_file()) else {
        return Ok(None);
    };
    let (offset, length) = image(&file)?;
    // Read the loop from a copy of the bundle in the recovery's own memory:
    // one opened where it lies on a slot partition holds that partition
    // open, and a package cannot remake the partitions while any of their
    // devices is held. The copy lasts the recovery's life, and a second ask
    // for the same bundle finds it there.
    let copy = Path::new(BUNDLE_COPIES).join(format!("{name}.apex"));
    let wanted = fs::metadata(&file).with_context(|| format!("read {}", file.display()))?.len();
    if fs::metadata(&copy).map(|m| m.len()).unwrap_or(0) != wanted {
        fs::create_dir_all(BUNDLE_COPIES).with_context(|| format!("make {BUNDLE_COPIES}"))?;
        fs::copy(&file, &copy).with_context(|| format!("copy {} to {}", file.display(), copy.display()))?;
    }
    let device = skyward_block::loopdev::attach(&copy, offset, length)?;
    fs::create_dir_all(&at).with_context(|| format!("make {}", at.display()))?;
    skyward_block::mount::mount_ro(&device, &at)?;
    Ok(Some(at))
}

/// Where the filesystem lies inside a bundle.
fn image(file: &Path) -> Result<(u64, u64)> {
    let f = fs::File::open(file).with_context(|| format!("open {}", file.display()))?;
    let mut bundle = zip::ZipArchive::new(f).with_context(|| format!("read what is in {}", file.display()))?;
    let entry = bundle.by_name(BUNDLE_IMAGE).with_context(|| format!("{} holds no {BUNDLE_IMAGE}", file.display()))?;
    if entry.compression() != zip::CompressionMethod::Stored {
        anyhow::bail!("{} keeps its {BUNDLE_IMAGE} packed, which cannot be opened where it lies", file.display());
    }
    let start = entry.data_start().with_context(|| format!("{BUNDLE_IMAGE} in {} says where it is not", file.display()))?;
    Ok((start, entry.size()))
}

/// What the service directory needs before it will run inside a recovery:
/// the directory itself, running, started by the recovery and kept
/// running as init keeps it, for the phone's own programs to register
/// with. Init is not asked to start it: the stock script names it
/// `critical`, so a directory that ends at once is started again and
/// again by init until init reboots the phone to the bootloader
/// (thyme, 2026-12-15: four ends in twenty seconds, no screen ever
/// shown), and the wait for it to answer held the pages back the whole
/// time. A directory already running, as one an earlier run of the
/// recovery service started, is left as it is.
///
/// The directory is the installed system's own where it is there, on
/// its own libraries named to its loader, and nothing is copied into
/// the recovery's own folder: copying the installed closure in beside
/// the recovery's libraries put two builds' libraries in one folder,
/// and every other program that looked there first — the phone's
/// hardware services among them — loaded the mixture and ended on the
/// symbols the two builds do not share (thyme, 2026-12-18).
pub fn start_service_directory() -> Result<()> {
    if running_directory().is_some() {
        return Ok(());
    }
    let program = directory_program(Path::new(INSTALLED_DIRECTORY_PROGRAM).exists());
    ensure!(Path::new(program).is_file(), "{program} is missing; is its partition mounted?");
    let mut service = skyward_config::Service { path: program.to_string(), ..Default::default() };
    service.libraries = DIRECTORY_LIBRARIES.iter().map(|l| l.to_string()).collect();
    crate::services::start(&[skyward_programs::secure::Started::from(service)], None)?;
    skyward_sys::kmsg(&format!("the service directory runs from {program}, started by the recovery"))
}

/// Tell the phone's service directory of the services in `wanted`, which
/// the phone's own programs register and the recovery itself may serve.
/// The directory turns away a hardware service the running system does
/// not describe, and a recovery starts up describing only the few services
/// of its own. The recovery writes one description of its own for them
/// all: where a phone tells of a service differs from phone to phone, in a
/// description of one program or in the one a whole partition shares, and
/// the directory reads the whole of its description directory at once, so
/// that one file it cannot make sense of leaves it describing nothing.
pub fn publish_descriptions(wanted: &[String]) -> Result<()> {
    let into = Path::new(RECOVERY_DESCRIPTIONS);
    fs::create_dir_all(into).with_context(|| format!("make {}", into.display()))?;
    // Both directories read these as the users their init scripts name,
    // and what the recovery makes under its own umask is root's alone: the
    // folder and the description are given the modes the system's own have.
    fs::set_permissions(into, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .with_context(|| format!("open {} to every user", into.display()))?;
    let to = into.join(PHONE_DESCRIPTION);
    // A service told of twice has the directory take none of what it
    // reads, so what the descriptions the recovery ships with tell of
    // already, as they do of the boot control on some phones, is left out.
    let mut shipped = vec![PathBuf::from(RECOVERY_MANIFEST)];
    for entry in fs::read_dir(into).with_context(|| format!("read {}", into.display()))? {
        shipped.push(entry.with_context(|| format!("read {}", into.display()))?.path());
    }
    let mut told = Vec::new();
    for path in shipped.iter().filter(|p| **p != to && p.extension().is_some_and(|e| e == "xml") && p.is_file()) {
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let services = skyward_programs::description::read(&text).with_context(|| format!("read {}", path.display()))?;
        told.extend(services.iter().map(skyward_programs::description::Described::name));
    }
    let untold: Vec<String> = wanted.iter().filter(|name| !told.contains(name)).cloned().collect();
    fs::write(&to, skyward_programs::description::offering(&untold)?).with_context(|| format!("write {}", to.display()))?;
    fs::set_permissions(&to, std::os::unix::fs::PermissionsExt::from_mode(0o644)).with_context(|| format!("let every user read {}", to.display()))?;
    let rewritten = say_framework(into)?;
    // No directory running yet reads these as it starts, so there is
    // nothing to ask and nothing to start again. Asking init to restart
    // one that is not running starts its `critical` service instead,
    // whose ends reboot the phone to the bootloader.
    if running_directory().is_none() {
        return Ok(());
    }
    // The directory reads the descriptions once and keeps to them, so one
    // that read them before these were written has to start again to see
    // these. One an earlier run of the recovery service had start again
    // knows them already, and is left with what has registered with it
    // since.
    let binder = skyward_binder::driver::Binder::open()?;
    // The first it does not know described settles that it starts again.
    // A directory that has no call to ask, as Android 11's does not, is
    // not asked: it starts again only where the descriptions it reads
    // were rewritten, and what it knows of them is trusted.
    let mut unknown = false;
    if skyward_binder::service::declares()? {
        for name in wanted {
            if !skyward_binder::service::declared(&binder, name).with_context(|| format!("ask the service directory whether it knows {name} described"))? {
                unknown = true;
                break;
            }
        }
    }
    if (unknown || rewritten > 0) && crate::services::running(DIRECTORY_PROGRAM).is_none() {
        // The directory running is the one the recovery itself started
        // from the installed system, which init does not run: asking
        // init to restart the name would start its own `critical`
        // directory beside it. The descriptions written above are read
        // by the next start of the recovery's directory; this run goes
        // on with the ones it has.
        skyward_sys::kmsg("the service directory the recovery started keeps the descriptions it read; init is not asked to restart it")?;
    } else if unknown || rewritten > 0 {
        // It comes back knowing nothing of what had registered with it,
        // and nothing registers again by itself, so init starts each of
        // those services again, as the installed system's init does
        // whenever its directory restarts.
        let registered = registered()?;
        let was = running_directory();
        skyward_sys::set_prop("ctl.restart", DIRECTORY_SERVICE).context("have the service directory start again")?;
        answering_again(was)?;
        register_again(&registered)?;
    }
    Ok(())
}

/// What has registered with the service directory, each with the init
/// service whose process serves it; the directory's own entry is left out.
fn registered() -> Result<Vec<(String, String)>> {
    let Some(directory) = running_directory() else { return Ok(Vec::new()) };
    let binder = skyward_binder::driver::Binder::open()?;
    let started = skyward_sys::props(SERVICE_PIDS);
    let mut out = Vec::new();
    for name in skyward_binder::service::names(&binder)? {
        let Some(service) = skyward_binder::service::find(&binder, &name)? else { continue };
        let pid = skyward_binder::service::pid(&service).with_context(|| format!("ask which process serves {name}"))?;
        if pid == directory {
            continue;
        }
        let (prop, _) = started
            .iter()
            .find(|(_, value)| value.parse() == Ok(pid))
            .with_context(|| format!("{name} is served by process {pid}, which init does not run, so nothing would register it again"))?;
        out.push((name, prop[SERVICE_PIDS.len()..].to_string()));
    }
    Ok(out)
}

/// Have init start again the services behind what had registered, and wait
/// until each name is registered once more. A restart through init waits
/// out the pause it keeps between two starts of a service, seconds after
/// the service last started; stopping it and starting it does not.
fn register_again(registered: &[(String, String)]) -> Result<()> {
    let services: BTreeSet<&str> = registered.iter().map(|(_, service)| service.as_str()).collect();
    for service in &services {
        skyward_sys::set_prop("ctl.stop", service).with_context(|| format!("have init stop {service}"))?;
    }
    for service in &services {
        skyward_sys::wait_prop(&format!("init.svc.{service}"), "stopped", STOP_TIMEOUT)?;
        skyward_sys::set_prop("ctl.start", service).with_context(|| format!("have init start {service} again"))?;
    }
    let binder = skyward_binder::driver::Binder::open()?;
    let until = Instant::now() + REGISTER_TIMEOUT;
    for (name, service) in registered {
        while skyward_binder::service::find(&binder, name)?.is_none() {
            ensure!(Instant::now() < until, "{name} has not registered again since init started {service} again");
            std::thread::sleep(Duration::from_millis(50));
        }
        skyward_sys::kmsg(&format!("{name} registered again from {service}"))?;
    }
    Ok(())
}

/// A description of what the running system offers, rather than of what
/// the phone's own partitions carry. A recovery publishes a description
/// into the place both readers take as the framework's, and the newer of
/// the two readers drops the whole set over one description that says it
/// is the phone's.
fn as_framework(text: &str) -> String {
    text.replace("type=\"device\"", "type=\"framework\"").replace("type='device'", "type='framework'")
}

/// Say the same of the descriptions already there, which a recovery ships
/// with, and give how many had to be rewritten.
fn say_framework(dir: &Path) -> Result<usize> {
    let mut rewritten = 0;
    for entry in fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry.with_context(|| format!("read {}", dir.display()))?.path();
        if path.extension().is_none_or(|e| e != "xml") {
            continue;
        }
        let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        let said = as_framework(&text);
        if said != text {
            fs::write(&path, said).with_context(|| format!("rewrite {}", path.display()))?;
            rewritten += 1;
        }
    }
    Ok(rewritten)
}

/// Wait until the service directory is a new process and takes calls
/// again. init is only asked to restart it, so for a moment the one that
/// has not read the new descriptions is still the one answering.
fn answering_again(was: Option<u32>) -> Result<()> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let now = running_directory();
        // Looking the directory up in itself answers nothing, and that it
        // answers at all is the whole question.
        if now.is_some() && now != was && crate::services::reachable() {
            return Ok(());
        }
        if std::time::Instant::now() >= until {
            anyhow::bail!("the service directory did not come back");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_installed_systems_directory_is_taken_before_the_recoverys() {
        assert_eq!(directory_program(true), "/mnt/system/system/bin/servicemanager");
        assert_eq!(directory_program(false), "/system/bin/servicemanager");
    }
}
