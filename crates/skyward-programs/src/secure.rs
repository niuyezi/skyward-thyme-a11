//! The programs a recovery starts to use the keys the phone keeps in its
//! secure world, found in what the phone's own partitions say: which
//! program serves each service the recovery asks, and how the phone's init
//! starts it.

use crate::description::{Described, Kind};
use crate::phone::{Happens, Phone};
use crate::script::{Program, Socket};
use anyhow::{bail, ensure, Context, Result};
use skyward_config::Service;
use std::path::Path;

/// The key service, by its package and its interface, which Android 12 and
/// later name KeyMint and Android 11 and earlier name Keymaster.
const KEYMASTER: (&str, &str) = ("android.hardware.security.keymint", "IKeyMintDevice");
const KEY_MASTER_OLD: (&str, &str) = ("android.hardware.keymaster", "IKeymasterDevice");

/// The packages whose services the KeyMint program serves besides: it is one
/// program behind them all.
const KEY_PACKAGES: [&str; 3] = ["android.hardware.security.keymint", "android.hardware.security.secureclock", "android.hardware.security.sharedsecret"];

/// The credential service and the boot control, each by its package and
/// its interface; a phone has either as a service of the newer kind or of
/// the older.
const CREDENTIALS: (&str, &str) = ("android.hardware.gatekeeper", "IGatekeeper");
const BOOT: (&str, &str) = ("android.hardware.boot", "IBootControl");

/// The weaver, on phones that keep a part of each user's secret in a
/// secure element.
const WEAVER: &str = "android.hardware.weaver.IWeaver/default";

/// The service of one secure element, by its package and its interface,
/// and what the ones built into the phone are named after, as opposed to
/// the SIM cards'.
const ELEMENT: (&str, &str) = ("android.hardware.secure_element", "ISecureElement");
const EMBEDDED: &str = "eSE";

/// Android's secure element service, which in the system an app serves and
/// in a recovery the recovery does.
const ELEMENT_SERVICE: &str = skyward_omapi::SERVICE;

/// Which of a service the recovery asks: the one every phone has.
const INSTANCE: &str = "default";

/// What a weaver reaches its secure element through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Through {
    /// Android's secure element service.
    ElementService,
    /// A service of the secure element's maker's own, by its interface.
    Own(&'static str),
}

/// The driver of the chip a secure element is in: the kernel module it is,
/// which the phone loads as it boots and a recovery leaves out, and the
/// device node it makes, which the secure element's own service opens as
/// the account the phone's rules for its nodes give it to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Driver {
    pub module: &'static str,
    pub node: &'static str,
}

/// The driver of NXP's NFC controller, which NXP's secure element is in.
const NXP_CONTROLLER: Driver = Driver { module: "nxp-nci", node: "/dev/nq-nci" };

/// The makes of weaver, each by what the name of its program ends in, the
/// longer endings first, with the driver its secure element takes where a
/// recovery has to load one: Thales' and NXP's go through Android's secure
/// element service, and Goodix's, whose program is named after no maker,
/// through Goodix's own.
const WEAVERS: [(&str, Through, Option<Driver>); 3] = [
    (".thales", Through::ElementService, None),
    (".nxp-qti", Through::ElementService, Some(NXP_CONTROLLER)),
    ("weaver-service", Through::Own("vendor.goodix.hardware.secure_element_aidl.IGdxEse"), None),
];

/// Qualcomm's programs between Android and the secure world, by the names
/// of their files: the one that registers the listeners the secure world
/// calls back through, with the property it sets once they are registered,
/// and the ones the secure world's apps are opened through.
const LISTENERS: &str = "qseecomd";
const LISTENERS_READY: &str = "vendor.sys.listeners.registered";
const OPENERS: [&str; 2] = ["ssgtzd", "hlosminkdaemon"];

/// The directory for hardware services of the older kind, by the name init
/// knows it under, and the property it sets once it takes calls.
const HARDWARE_DIRECTORY: &str = "hwservicemanager";
const HARDWARE_DIRECTORY_READY: &str = "hwservicemanager.ready";
/// Where the recovery keeps the directory for hardware services, for a
/// phone whose system partition is not among those the recovery reads the
/// scripts of: the directory is a program of the system partition, which
/// the recovery carries itself and starts from here.
const SYSTEM_DIRECTORY_PROGRAM: &str = "/system/bin/hwservicemanager";

/// The same directory as the installed system carries it. It is taken
/// before the recovery's own where it is there: the two are built with
/// the libraries of their own builds, and a recovery built on a stock
/// ramdisk may carry a directory whose libraries the installed system
/// does not match (thyme's stock Android 13 ramdisk, 2026-12-18: its
/// directory ended again and again on the installed system's libraries,
/// and its own folder does not even hold some of them).
const INSTALLED_DIRECTORY_PROGRAM: &str = "/mnt/system/system/bin/hwservicemanager";

/// Which hardware directory to start, from whether the installed
/// system's own is there.
fn hardware_directory_program(installed: bool) -> &'static str {
    if installed { INSTALLED_DIRECTORY_PROGRAM } else { SYSTEM_DIRECTORY_PROGRAM }
}

/// The key store of the installed system, where Android 12 and later keep
/// it: the system partition is mounted at `/mnt/system` and keeps its own
/// files under `system/` there, as the folders of its libraries below say.
/// Where the phone's vendor has only the older kind of key service, this
/// one offers a key service of the newer kind built on it, and reads back
/// the key blobs that system wrote in that form. It is the one to start:
/// it is of the installed system's own generation, libraries and all, so
/// no base image has to carry a copy of another generation's.
const INSTALLED_KEY_STORE: &str = "/mnt/system/system/bin/keystore2";

/// The key store the recovery's own base carries, where it carries one.
/// It is only a fallback for a system of Android 12 or later whose own
/// could not be found where it is mounted — an older base image built on
/// another recovery's ramdisk, which brought its own — and never the one
/// an Android 11 system is given: that system has no key store of this
/// kind, its blobs are read through the older key service directly, and
/// starting a newer generation's store over it would put a compat service
/// in front of a key service that needs none.
const BASE_KEY_STORE: &str = "/system/bin/keystore2";

/// Where the key store a recovery starts came from, for the log: the
/// installed system's own, the base image's as a fallback, or none, where
/// the older key service is used as it is (or the phone has the newer
/// kind natively and needs no compat at all).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStoreSource {
    Installed,
    Base,
    None,
}

impl KeyStoreSource {
    /// The word the log names the source by.
    pub fn said(self) -> &'static str {
        match self {
            KeyStoreSource::Installed => "installed",
            KeyStoreSource::Base => "base",
            KeyStoreSource::None => "none",
        }
    }

    /// The program started, where one is.
    pub fn path(self) -> Option<&'static str> {
        match self {
            KeyStoreSource::Installed => Some(INSTALLED_KEY_STORE),
            KeyStoreSource::Base => Some(BASE_KEY_STORE),
            KeyStoreSource::None => None,
        }
    }

    /// The folders its libraries are looked for in. The installed system's
    /// store runs on its own system's libraries — the bootstrap folder,
    /// the system's, and system_ext's, then the bundle the partitions
    /// were built against, as [`libraries_of`] gives a program of the
    /// system partition — so its compat libraries are of its own
    /// generation. The base image's runs on the folders its loader looks
    /// in when nothing names it others, which is where it ran before it
    /// was named any: its own generation's libraries, not the installed
    /// system's, which may have none of the compat ones it asks for.
    fn libraries(self, bundle: Option<&Path>) -> Vec<String> {
        match self {
            KeyStoreSource::Installed => libraries_of(INSTALLED_KEY_STORE, bundle),
            KeyStoreSource::Base => BASE_LIBRARIES.iter().map(|l| l.to_string()).collect(),
            KeyStoreSource::None => Vec::new(),
        }
    }
}

/// The folders the base image's key store finds its libraries in: the ones
/// Android's loader looks in when nothing names it others.
const BASE_LIBRARIES: [&str; 3] = ["/system/lib64", "/odm/lib64", "/vendor/lib64"];

/// Which key store to start over a key service of the older kind, from
/// whether each is there and the installed system's SDK level where it
/// could be read. The installed system's own is taken wherever it is
/// there. An Android 11 system (SDK 30 or below) is given none, whatever
/// either place carries: it has no store of this kind and is read through
/// the older key service directly. Only a system of Android 12 or later
/// whose own store was not found falls back to the base image's; where
/// the SDK level could not be read, that fallback is kept too, as it is
/// the only compat an Android 12 or 13 system whose store was missed has,
/// and the source is logged so the log says which was started.
fn key_store_source_of(installed: bool, base: bool, sdk: Option<u32>) -> KeyStoreSource {
    if sdk.is_some_and(|sdk| sdk <= 30) {
        return KeyStoreSource::None;
    }
    match (installed, base) {
        (true, _) => KeyStoreSource::Installed,
        (false, true) => KeyStoreSource::Base,
        (false, false) => KeyStoreSource::None,
    }
}

/// Where the key store among `steps` came from, by the program they start:
/// what the log is told before they are done.
pub fn key_store_source(steps: &[Step]) -> KeyStoreSource {
    for program in programs(steps) {
        match program.service.path.as_str() {
            INSTALLED_KEY_STORE => return KeyStoreSource::Installed,
            BASE_KEY_STORE => return KeyStoreSource::Base,
            _ => {}
        }
    }
    KeyStoreSource::None
}

/// Where that key store keeps its records. The data partition is of no use
/// to a recovery, so they are kept where they last only while it runs.
const KEY_STORE_RECORDS: &str = "/tmp/misc/keystore";

/// The service it registers under once it is ready.
const KEY_STORE_SERVICE: &str = "android.system.keystore2.IKeystoreService/default";

/// The other service it registers, which hands out a key service of the
/// newer kind. The directory takes a service only where it is told the
/// phone describes it, and the recovery's is told before anything
/// registers.
const KEY_STORE_COMPAT: &str = "android.security.compat.IKeystoreCompatService/default";

/// The folders a vendor or odm program's own partition carries its
/// libraries in, with the vendor partition's folder of hardware
/// libraries, where Android has a program on either partition look too.
const VENDOR_LIBRARIES: [&str; 2] = ["/vendor/lib64", "/vendor/lib64/hw"];
const ODM_LIBRARIES: [&str; 3] = ["/vendor/lib64", "/vendor/lib64/hw", "/odm/lib64"];

/// The installed system's own folders, for a program of its partition:
/// the bootstrap folder its early programs run on, its own, system_ext's,
/// and the bundle that carries the text libraries some of its programs
/// ask for through others — the key store's database library asks for
/// one of those, and without the bundle opened and named here it does
/// not start at all (thyme, 2026-12-18). A folder that is not there is
/// passed over by the loader, so naming it costs a phone without the
/// bundle nothing.
const SYSTEM_LIBRARIES: [&str; 4] = [
    "/mnt/system/system/lib64/bootstrap",
    "/mnt/system/system/lib64",
    "/mnt/system_ext/lib64",
    "/apex/com.android.i18n/lib64",
];

/// The installed system's folders, where a program on the vendor or the
/// odm partition finds the libraries it shares with the system: the ones
/// Android lets such a program share, which a recovery may not carry.
const SHARED_LIBRARIES: [&str; 2] = ["/mnt/system/system/lib64", "/mnt/system/system/lib64/bootstrap"];

/// The recovery's own folder, where a vendor or odm program looks last.
/// It used to come first, on the thought that the vendor partition's own
/// copies of the lowest libraries would not be understood by the
/// recovery's service directory; but a recovery built on a stock ramdisk
/// carries only some of those libraries, of a build the installed system
/// does not match — thyme's stock Android 13 ramdisk holds a
/// libhidlbase that asks its libc for a symbol that libc does not carry,
/// so every hardware service that loaded it ended at once (2026-12-18).
/// The bundle the partitions were built against and the installed
/// system's own folders are the matched set those programs run on when
/// the phone itself starts them, so they come first now, the partition's
/// own next, and the recovery's only for what none of those has.
const RECOVERY_LIBRARIES: [&str; 1] = ["/system/lib64"];

/// The folders the program a script names `path` finds its libraries in,
/// in the order they are looked in. A program of the system partition
/// looks in the installed system's folders, then `bundle`, where a
/// recovery has opened the libraries the phone's partitions were built
/// against. A program of the vendor or odm partition looks in the bundle
/// first — it is the set its partition was built against — then the
/// installed system's shared folders, then its own partition's, and the
/// recovery's own last, for the reason [`RECOVERY_LIBRARIES`] gives.
pub(crate) fn libraries_of(path: &str, bundle: Option<&Path>) -> Vec<String> {
    let bundle = bundle.map(|dir| dir.to_string_lossy().into_owned());
    let words = |folders: &[&str]| folders.iter().map(|l| l.to_string()).collect::<Vec<_>>();
    match path.split('/').nth(1) {
        Some("vendor") => bundle.into_iter().chain(words(&VENDOR_LIBRARIES)).chain(words(&SHARED_LIBRARIES)).chain(words(&RECOVERY_LIBRARIES)).collect(),
        Some("odm") => bundle.into_iter().chain(words(&ODM_LIBRARIES)).chain(words(&SHARED_LIBRARIES)).chain(words(&RECOVERY_LIBRARIES)).collect(),
        _ => words(&SYSTEM_LIBRARIES).into_iter().chain(bundle).collect(),
    }
}

/// A program to start, with what init gives it that a recovery has to
/// give it too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub service: Service,
    pub sockets: Vec<Socket>,
    pub environment: Vec<(String, String)>,
    /// It holds on to a service the recovery serves itself, which goes
    /// when the recovery's own program ends: one an earlier run of the
    /// recovery left running is ended and started anew.
    pub anew: bool,
}

impl From<Service> for Started {
    /// A program init gives nothing besides what `service` says.
    fn from(service: Service) -> Started {
        Started { service, sockets: Vec::new(), environment: Vec::new(), anew: false }
    }
}

/// One thing to do, in the order they are done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Start a program of the phone's and wait until it is ready.
    Start(Box<Started>),
    /// Load the driver of the chip a secure element is in, and give the
    /// node it makes to whom the phone's own rules give it.
    Drive(Driver),
    /// Serve Android's secure element service, with a reader for each
    /// secure element whose own service has registered by then.
    ServeElements,
}

/// What a program is ready with.
enum Ready {
    Nothing,
    Property(&'static str),
    Service(String),
    HardwareService(String),
}

/// What to do, in order: start the listeners and the openers of the secure
/// world, the key service, the phone's key store where its system carries
/// only the older kind of key service and the store is where a service of
/// the newer kind comes from, the directory for hardware services where the
/// phone has services of the older kind, and the credential service; on a
/// phone with a weaver, load the driver its secure element takes, start
/// what the weaver reaches its secure element through, serving Android's
/// secure element service where that is what it goes through, and the
/// weaver; and start the boot control.
pub fn steps(phone: &Phone) -> Result<Vec<Step>> {
    let mut out = Vec::new();
    let start = |out: &mut Vec<Step>, started: Started| out.push(Step::Start(Box::new(started)));
    if let Some(listeners) = named(phone, LISTENERS)? {
        start(&mut out, started(phone, listeners, Ready::Property(LISTENERS_READY), Vec::new()));
    }
    for opener in OPENERS {
        if let Some(program) = named(phone, opener)? {
            start(&mut out, started(phone, program, Ready::Nothing, Vec::new()));
        }
    }

    // The key service comes as the newer kind, KeyMint, on Android 12 and
    // later, and as the older kind, Keymaster, on Android 11 and earlier.
    // Take whichever the phone describes.
    let (keys_name, keys_kind) = offered(phone, KEYMASTER)
        .or_else(|| offered(phone, KEY_MASTER_OLD))
        .context("the phone describes no key service")?;
    let (credentials, credentials_kind) = offered(phone, CREDENTIALS).context("the phone describes no credential service")?;
    let (boot, boot_kind) = offered(phone, BOOT).context("the phone describes no boot control")?;
    // The directory for hardware services comes before any of them: a
    // service of the older kind registers with it as it starts, and one
    // started before the directory is up ends where it cannot register,
    // again and again, which leaves nothing for the recovery to reach.
    if keys_kind == Kind::Hidl || credentials_kind == Kind::Hidl || boot_kind == Kind::Hidl {
        match phone.programs.iter().find(|p| p.name == HARDWARE_DIRECTORY && phone.carries(p)) {
            Some(directory) => start(&mut out, started(phone, directory, Ready::Property(HARDWARE_DIRECTORY_READY), Vec::new())),
            // A phone whose directory is on the system partition describes
            // it in no script the recovery reads: the directory is then the
            // recovery's own program, started from where the recovery keeps
            // it, with the libraries a program of the system partition
            // finds its own in.
            None => {
                let program = hardware_directory_program(Path::new(INSTALLED_DIRECTORY_PROGRAM).exists());
                let service = Service {
                    path: program.to_string(),
                    libraries: libraries_of(program, phone.bundle.as_deref()),
                    ready_property: Some(HARDWARE_DIRECTORY_READY.to_string()),
                    ..Default::default()
                };
                start(&mut out, Started::from(service));
            }
        }
    }
    let keys = match keys_kind {
        Kind::Aidl => behind(phone, "the key service", &keys_name, |file| file.contains("keymint") && !file.contains("strongbox"))?,
        // The older kind's program is named with the version it serves,
        // as android.hardware.keymaster@4.0-service-qti is: a helper of
        // the phone's own, as keymasterd, which mends the key service
        // after a subsystem restart and registers nothing, is named
        // without one and is left alone.
        Kind::Hidl => behind(phone, "the key service", &keys_name, |file| file.contains("keymaster@") && !file.contains("strongbox"))?,
    };
    let ready_with = match keys_kind {
        Kind::Aidl => Ready::Service(keys_name.clone()),
        Kind::Hidl => Ready::HardwareService(keys_name.clone()),
    };
    let with_keys = |d: &Described| d.instance == INSTANCE && KEY_PACKAGES.contains(&d.package.as_str());
    let registers = match keys_kind {
        Kind::Aidl => besides(phone, keys, &keys_name, with_keys),
        // The older kind registers with the hardware directory, which takes
        // what the phone describes of it; nothing else of the program's is
        // told of it here.
        Kind::Hidl => Vec::new(),
    };
    start(&mut out, started(phone, keys, ready_with, registers));

    // The key store starts once the older kind it is built on is up. Which
    // one is probed where it stands: the installed system's own first, the
    // base image's only as a fallback, and none for an Android 11 system,
    // whose SDK level the installed system's own properties give. The
    // compat service it registers is told of before it starts, as the
    // directory takes a service only where it is told the phone describes
    // it, whichever store it is.
    if keys_kind == Kind::Hidl {
        let sdk = phone.properties.get("ro.build.version.sdk").and_then(|sdk| sdk.trim().parse().ok());
        let source = key_store_source_of(Path::new(INSTALLED_KEY_STORE).exists(), Path::new(BASE_KEY_STORE).exists(), sdk);
        if let Some(path) = source.path() {
            let service = Service {
                path: path.to_string(),
                args: vec![KEY_STORE_RECORDS.to_string()],
                libraries: source.libraries(phone.bundle.as_deref()),
                ready_service: Some(KEY_STORE_SERVICE.to_string()),
                registers: vec![KEY_STORE_COMPAT.to_string()],
                user: Some("root".to_string()),
                groups: vec!["keystore".to_string(), "readproc".to_string(), "log".to_string()],
                ..Default::default()
            };
            start(&mut out, Started::from(service));
        }
    }

    let ready = |name: String, kind: Kind| match kind {
        Kind::Aidl => Ready::Service(name),
        Kind::Hidl => Ready::HardwareService(name),
    };
    let alone = |_: &Described| false;
    let program = behind(phone, "the credential service", &credentials, |file| file.contains("gatekeeper"))?;
    let registers = besides(phone, program, &credentials, alone);
    start(&mut out, started(phone, program, ready(credentials, credentials_kind), registers));

    if described(phone, Kind::Aidl, WEAVER).is_some() {
        out.extend(weaver(phone)?);
    }

    let program = behind(phone, "the boot control", &boot, |file| file.starts_with(BOOT.0))?;
    let registers = besides(phone, program, &boot, alone);
    start(&mut out, started(phone, program, ready(boot, boot_kind), registers));
    Ok(out)
}

/// The description that tells of the service `name`, where it is the one
/// of `program` alone: a description named as the program's script is
/// tells of what that program registers and of nothing else. One named
/// otherwise may tell of what several programs register, as the one a
/// whole partition shares does, or one that tells of an NFC chip's service
/// and of the secure element's in the chip.
fn own_description<'a>(phone: &'a Phone, program: &Program, name: &str) -> Option<&'a str> {
    let told = described(phone, Kind::Aidl, name)?;
    (!program.script.is_empty() && stem(&program.script) == stem(&told.file)).then_some(told.file.as_str())
}

/// What `program`, ready with the service `name`, registers besides it,
/// which the service directory takes only when it is told of them too:
/// every other service of the newer kind its own description tells of, and
/// whichever of all the phone describes `also` takes.
fn besides(phone: &Phone, program: &Program, name: &str, also: impl Fn(&Described) -> bool) -> Vec<String> {
    let own = own_description(phone, program, name);
    let mut out = Vec::new();
    for service in phone.services.iter().filter(|s| s.described.kind == Kind::Aidl) {
        let other = service.described.name();
        if (own == Some(service.file.as_str()) || also(&service.described)) && other != name && !out.contains(&other) {
            out.push(other);
        }
    }
    out
}

/// The programs among `steps`, in order.
pub fn programs(steps: &[Step]) -> Vec<&Started> {
    steps
        .iter()
        .filter_map(|step| match step {
            Step::Start(started) => Some(started.as_ref()),
            Step::Drive(_) | Step::ServeElements => None,
        })
        .collect()
}

/// What starting the weaver takes: the driver of the chip its secure
/// element is in, what it reaches the secure element through, and then the
/// weaver itself.
fn weaver(phone: &Phone) -> Result<Vec<Step>> {
    let mut out = Vec::new();
    let program = behind(phone, "the weaver", WEAVER, |file| file.contains("weaver-service"))?;
    let file = file_name(program);
    let (_, through, driver) = WEAVERS.iter().find(|(ending, ..)| file.ends_with(ending)).with_context(|| format!("{} is a weaver of a make the recovery does not know", program.path))?;
    out.extend(driver.map(Step::Drive));
    match through {
        Through::Own(interface) => {
            let own = phone
                .services
                .iter()
                .find(|s| s.described.kind == Kind::Aidl && format!("{}.{}", s.described.package, s.described.interface) == *interface)
                .with_context(|| format!("{} goes through {interface}, which the phone does not describe", program.path))?;
            out.push(Step::Start(Box::new(element(phone, &own.described.name())?)));
        }
        Through::ElementService => {
            ensure!(described(phone, Kind::Aidl, ELEMENT_SERVICE).is_some(), "{} goes through {ELEMENT_SERVICE}, which the phone does not describe", program.path);
            let embedded: Vec<String> = phone
                .services
                .iter()
                .map(|s| &s.described)
                .filter(|d| d.kind == Kind::Aidl && (d.package.as_str(), d.interface.as_str()) == ELEMENT && d.instance.starts_with(EMBEDDED))
                .map(Described::name)
                .collect();
            ensure!(!embedded.is_empty(), "{} goes through a secure element built into the phone, and the phone describes the service of none", program.path);
            for name in embedded {
                let started = element(phone, &name)?;
                if !out.iter().any(|step| matches!(step, Step::Start(s) if s.service.path == started.service.path)) {
                    out.push(Step::Start(Box::new(started)));
                }
            }
            out.push(Step::ServeElements);
        }
    }
    let mut weaver = started(phone, program, Ready::Service(WEAVER.into()), besides(phone, program, WEAVER, |_| false));
    weaver.anew = *through == Through::ElementService;
    out.push(Step::Start(Box::new(weaver)));
    Ok(out)
}

/// The program behind the service of a secure element registered as
/// `name`: it is ready with the secure element's own service, which is
/// `name` itself or the one the program's own description tells of beside
/// it.
fn element(phone: &Phone, name: &str) -> Result<Started> {
    let program = behind(phone, "a secure element's service", name, |file| file.contains("secure_element"))?;
    let told = described(phone, Kind::Aidl, name).expect("the service was found among those described");
    let of_an_element = |d: &Described| (d.package.as_str(), d.interface.as_str()) == ELEMENT;
    let own = match of_an_element(&told.described) {
        true => name.to_string(),
        false => {
            let beside = own_description(phone, program, name).and_then(|file| phone.services.iter().find(|s| s.file == file && s.described.kind == Kind::Aidl && of_an_element(&s.described)));
            beside.with_context(|| format!("{} registers {name}, and its description tells of the service of no secure element beside it", program.path))?.described.name()
        }
    };
    let registers = besides(phone, program, &own, |_| false);
    Ok(started(phone, program, Ready::Service(own), registers))
}

/// The description of the service `name` of `kind`, where the phone
/// describes it.
fn described<'a>(phone: &'a Phone, kind: Kind, name: &str) -> Option<&'a crate::phone::Service> {
    phone.services.iter().find(|s| s.described.kind == kind && s.described.name() == name)
}

/// The name the phone has the default service of `interface` under, and
/// its kind: the newer kind where it has it, else the older at the highest
/// version it describes.
fn offered(phone: &Phone, (package, interface): (&str, &str)) -> Option<(String, Kind)> {
    let of = |kind: Kind| phone.services.iter().map(|s| &s.described).filter(move |d| d.kind == kind && d.package == package && d.interface == interface && d.instance == INSTANCE);
    if let Some(newer) = of(Kind::Aidl).next() {
        return Some((newer.name(), Kind::Aidl));
    }
    let version = |d: &&Described| -> Vec<u32> { d.version.iter().flat_map(|v| v.split('.')).filter_map(|n| n.parse().ok()).collect() };
    of(Kind::Hidl).max_by_key(version).map(|older| (older.name(), Kind::Hidl))
}

/// The name of a program's file.
fn file_name(program: &Program) -> &str {
    program.path.rsplit('/').next().unwrap_or(&program.path)
}

/// The name of a file without what follows its last dot, which a script
/// and a description that belong to one program share.
fn stem(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.rsplit_once('.').map_or(file, |(stem, _)| stem)
}

/// The one program the phone runs whose file is named `file`; none where
/// the phone has none.
fn named<'a>(phone: &'a Phone, file: &str) -> Result<Option<&'a Program>> {
    one(phone, file, phone.programs.iter().filter(|p| file_name(p) == file).collect())
}

/// Whether init starts `program` only when a service its section says it
/// registers is asked for. Nothing can count on such a program for any
/// other service, which would be there only while something else had
/// asked for one of those.
fn on_demand(program: &Program) -> bool {
    program.disabled && !program.interfaces.is_empty()
}

/// The one program the phone runs that serves `name`: one whose script
/// says it registers it; else one whose script is named as the description
/// that tells of the service is; else one whose file `matches`. A program
/// started only on demand is one of the first kind or none.
fn behind<'a>(phone: &'a Phone, what: &str, name: &str, matches: impl Fn(&str) -> bool) -> Result<&'a Program> {
    let saying: Vec<&Program> = phone.programs.iter().filter(|p| p.interfaces.iter().any(|i| i == name)).collect();
    let may: Vec<&Program> = phone.programs.iter().filter(|p| !on_demand(p)).collect();
    let described_with: Vec<&Program> = match phone.services.iter().find(|s| s.described.name() == name) {
        Some(service) => may.iter().copied().filter(|p| !p.script.is_empty() && stem(&p.script) == stem(&service.file)).collect(),
        None => Vec::new(),
    };
    let matching: Vec<&Program> = may.iter().copied().filter(|p| matches(file_name(p))).collect();
    for candidates in [saying, described_with, matching] {
        if let Some(program) = one(phone, what, candidates)? {
            return Ok(program);
        }
    }
    bail!("no script of the phone's runs {what}, which would register {name}")
}

/// The one of `candidates` the phone's init runs: those it runs for
/// certain before those it may run. More than one is refused, as nothing
/// here tells which the phone means.
fn one<'a>(phone: &Phone, what: &str, candidates: Vec<&'a Program>) -> Result<Option<&'a Program>> {
    for wanted in [Happens::Yes, Happens::Maybe] {
        let running: Vec<&Program> = candidates.iter().copied().filter(|p| phone.runs(p) == wanted).collect();
        match running[..] {
            [] => continue,
            [program] => return Ok(Some(program)),
            _ => bail!("the phone runs more than one program for {what}: {}", running.iter().map(|p| p.path.as_str()).collect::<Vec<_>>().join(", ")),
        }
    }
    Ok(None)
}

/// `program` as it is started: from where its partition is mounted, as
/// the user, in the groups and with the capabilities its script gives it,
/// with the libraries of its partition. It is kept running whatever its
/// script says of starting it once: what a recovery starts it for is the
/// service it registers.
///
/// The key and the credential service run as root, whatever their scripts
/// say: they reach the secure world through the qseecom device, which the
/// phone's own rules give to root alone, and a recovery that runs them as
/// their scripts name has them end at once, again and again, where they
/// cannot open it.
fn started(phone: &Phone, program: &Program, ready: Ready, registers: Vec<String>) -> Started {
    let (ready_property, ready_service, ready_hardware_service) = match ready {
        Ready::Nothing => (None, None, None),
        Ready::Property(name) => (Some(name.to_string()), None, None),
        Ready::Service(name) => (None, Some(name), None),
        Ready::HardwareService(name) => (None, None, Some(name)),
    };
    let service = Service {
        path: phone.started_from(&program.path),
        args: program.args.clone(),
        libraries: libraries_of(&program.path, phone.bundle.as_deref()),
        oneshot: false,
        ready_property,
        ready_service,
        registers,
        ready_hardware_service,
        when: None,
        user: Some("root".to_string()),
        groups: Vec::new(),
        capabilities: program.capabilities.clone().unwrap_or_default(),
    };
    Started { service, sockets: program.sockets.clone(), environment: program.environment.clone(), anew: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_installed_systems_key_store_is_taken_before_the_bases() {
        assert_eq!(key_store_source_of(true, true, Some(33)), KeyStoreSource::Installed);
        assert_eq!(key_store_source_of(true, false, Some(32)), KeyStoreSource::Installed);
        assert_eq!(KeyStoreSource::Installed.path(), Some("/mnt/system/system/bin/keystore2"));
        assert_eq!(KeyStoreSource::Installed.said(), "installed");
    }

    #[test]
    fn an_android_11_system_is_given_no_key_store() {
        // Whatever either place carries: A11 has no store of this kind,
        // and a base image of a newer generation must not put its compat
        // in front of the older key service A11 is read through directly.
        assert_eq!(key_store_source_of(false, true, Some(30)), KeyStoreSource::None);
        assert_eq!(key_store_source_of(true, true, Some(30)), KeyStoreSource::None);
        assert_eq!(key_store_source_of(false, false, Some(30)), KeyStoreSource::None);
        assert_eq!(KeyStoreSource::None.path(), None);
        assert_eq!(KeyStoreSource::None.said(), "none");
    }

    #[test]
    fn the_bases_key_store_is_only_a_fallback() {
        assert_eq!(key_store_source_of(false, true, Some(31)), KeyStoreSource::Base);
        assert_eq!(key_store_source_of(false, true, Some(33)), KeyStoreSource::Base);
        // The SDK level unread, the fallback is kept: it is the only
        // compat an A12/A13 system whose own store was missed has.
        assert_eq!(key_store_source_of(false, true, None), KeyStoreSource::Base);
        assert_eq!(key_store_source_of(false, false, Some(33)), KeyStoreSource::None);
        assert_eq!(key_store_source_of(false, false, None), KeyStoreSource::None);
        assert_eq!(KeyStoreSource::Base.path(), Some("/system/bin/keystore2"));
        assert_eq!(KeyStoreSource::Base.said(), "base");
    }

    #[test]
    fn each_key_store_runs_on_its_own_generations_libraries() {
        let bundle = Path::new("/apex/com.android.vndk.v30/lib64");
        assert_eq!(
            KeyStoreSource::Installed.libraries(Some(bundle)),
            ["/mnt/system/system/lib64/bootstrap", "/mnt/system/system/lib64", "/mnt/system_ext/lib64", "/apex/com.android.i18n/lib64", "/apex/com.android.vndk.v30/lib64"],
            "the installed system's store on the installed system's libraries, bundle after them"
        );
        assert_eq!(KeyStoreSource::Installed.libraries(None), SYSTEM_LIBRARIES);
        assert_eq!(KeyStoreSource::Base.libraries(Some(bundle)), BASE_LIBRARIES, "the base's store on the base's own folders, not the installed system's");
        assert!(KeyStoreSource::None.libraries(Some(bundle)).is_empty());
    }

    #[test]
    fn a_vendor_program_runs_on_the_matched_set_before_the_recoverys_own() {
        let bundle = Path::new("/apex/com.android.vndk.v30/lib64");
        assert_eq!(
            libraries_of("/vendor/bin/hw/android.hardware.keymaster@4.0-service-qti", Some(bundle)),
            [
                "/apex/com.android.vndk.v30/lib64",
                "/vendor/lib64",
                "/vendor/lib64/hw",
                "/mnt/system/system/lib64",
                "/mnt/system/system/lib64/bootstrap",
                "/system/lib64",
            ],
            "bundle and its own partition first, the shared folders after, the recovery's own folder last"
        );
        assert_eq!(
            libraries_of("/odm/bin/which.sh", None),
            ["/vendor/lib64", "/vendor/lib64/hw", "/odm/lib64", "/mnt/system/system/lib64", "/mnt/system/system/lib64/bootstrap", "/system/lib64"]
        );
    }

    #[test]
    fn the_installed_systems_hardware_directory_is_taken_before_the_recoverys() {
        assert_eq!(hardware_directory_program(true), "/mnt/system/system/bin/hwservicemanager");
        assert_eq!(hardware_directory_program(false), "/system/bin/hwservicemanager");
    }

    #[test]
    fn the_source_is_read_back_from_the_steps() {
        let step = |path: &str| Step::Start(Box::new(Started::from(Service { path: path.to_string(), ..Default::default() })));
        assert_eq!(key_store_source(&[step("/vendor/bin/hw/android.hardware.keymaster@4.0-service-qti"), step(INSTALLED_KEY_STORE)]), KeyStoreSource::Installed);
        assert_eq!(key_store_source(&[step(BASE_KEY_STORE)]), KeyStoreSource::Base);
        assert_eq!(key_store_source(&[step("/vendor/bin/hw/android.hardware.keymaster@4.0-service-qti")]), KeyStoreSource::None);
        assert_eq!(key_store_source(&[]), KeyStoreSource::None);
    }
}
