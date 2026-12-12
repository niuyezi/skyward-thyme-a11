//! Opening the data partition. A phone encrypts the whole of it with a key
//! its storage hardware holds, and encrypts each user's files again with a
//! key only that user's credential leads to. This is the first of the two:
//! what it opens holds every file, with the names and contents of the ones
//! that are a user's own still encrypted. A phone whose own table has the
//! partition encrypted in neither way keeps it as the plain filesystem it
//! is, which opens with no key and no key service.

use crate::encryption::{self, key_dir, target, Encryption};
use crate::gatekeeper::Gatekeeper;
use crate::keymint::KeyMint;
use crate::keystore::{StoredKey, Unwrap};
use crate::token::Token;
use crate::user::Bound;
use crate::weaver::Weaver;
use anyhow::{Context, Result};
use skyward_binder::driver::Binder;
use skyward_block::fsck::Checked;
use skyward_block::fstab::Entry;
use skyward_block::{dm, mount};
use std::path::{Path, PathBuf};

/// Where the data partition is mounted, and the name its decrypted form is
/// given among the device-mapper's devices.
pub const MOUNT: &str = "/data";
pub const MAPPED: &str = "userdata";

/// Where the phone keeps the files its users share between apps, a folder
/// for each user, and where the recovery shows the owner's, the way the
/// phone shows them to apps.
pub const SHARED_STORAGE: &str = "/data/media";
pub const SDCARD: &str = "/sdcard";

/// The phone's owner, the first of its users.
const OWNER: u32 = 0;

/// Unwrap the key the phone keeps for its data partition and give the
/// storage hardware the form of it that lasts until the phone is started
/// again.
pub fn storage_key(service: &KeyMint, entry: &Entry, encryption: &Encryption) -> Result<Vec<u8>> {
    hardware_key(service, &key_dir(entry)?, encryption.wrapped)
}

/// The key a directory holds, in the form the storage hardware takes for
/// this start of the phone. A key the hardware holds never appears as
/// itself: what comes back is wrapped again, for this start only.
fn hardware_key(service: &KeyMint, dir: &Path, wrapped: bool) -> Result<Vec<u8>> {
    let stored = StoredKey::load(dir).with_context(|| format!("read the key in {}", dir.display()))?;
    let key = stored.unwrap(Unwrap::Hardware(service)).with_context(|| format!("unwrap the key in {}", dir.display()))?;
    match wrapped {
        true => service.ephemeral_storage_key(&key).with_context(|| format!("make the key in {} usable now", dir.display())),
        false => Ok(key),
    }
}

/// What the phone's own table says about its data partition: every entry
/// it has for it, the one the system tries first first.
fn table() -> Result<Vec<Entry>> {
    let entries = skyward_block::fstab::read(MOUNT)?;
    anyhow::ensure!(!entries.is_empty(), "the phone's own table says nothing about {MOUNT}");
    Ok(entries)
}

/// Whether opening the data partition takes the phone's key service: it
/// does where the phone's table has the partition encrypted whole or its
/// files encrypted one by one. A partition the table has in neither way
/// opens on a phone whose key service is not running.
pub fn keyed() -> Result<bool> {
    let entries = table()?;
    Ok(encryption::whole(&entries)?.is_some() || encryption::files(&entries))
}

/// The key service a partition the phone encrypts is opened with.
fn key_service<'a, 'b>(keys: Option<&'a KeyMint<'b>>) -> Result<&'a KeyMint<'b>> {
    keys.context("the phone's table has its data partition encrypted, and the key service was not reached for it")
}

/// The data partition as [`open`] leaves it.
pub struct Opened {
    /// The device the partition is read and written through: decrypted
    /// where the phone encrypts the partition whole, and the partition
    /// itself where it does not.
    pub mapped: PathBuf,
    pub filesystem: String,
    /// How the check before mounting ended, where the phone's table asks
    /// for one.
    pub checked: Option<Checked>,
}

/// Open the phone's data partition: where the phone encrypts it whole,
/// unwrap the key it is encrypted with and give that to the storage
/// hardware; check the filesystem where the phone's table asks for it,
/// and mount it writable, as the phone mounts it. The names and contents
/// of each user's own files stay encrypted until that user's key is let in
/// as well. A partition that does not mount leaves no device behind.
fn open(keys: Option<&KeyMint>, entries: &[Entry]) -> Result<Opened> {
    let reached = reach(keys, entries)?;
    let mounted = (|| -> Result<(Option<Checked>, String)> {
        // A phone that names the partition once per filesystem it might
        // hold mounts it with the entry of the one it holds.
        let holds = skyward_block::probe::filesystem(&reached.device)?;
        let entry = entries.iter().find(|e| holds.as_ref() == Some(&e.filesystem)).unwrap_or(&entries[0]);
        let checked = match entry.extras.iter().any(|e| e == "check") {
            true => Some(skyward_block::fsck::check(&reached.device, &entry.filesystem)?),
            false => None,
        };
        std::fs::create_dir_all(MOUNT).with_context(|| format!("make {MOUNT}"))?;
        mount::mount(&reached.device, Path::new(MOUNT), &entry.filesystem, &entry.options)?;
        Ok((checked, entry.filesystem.clone()))
    })();
    match mounted {
        Ok((checked, filesystem)) => Ok(Opened { mapped: reached.device, filesystem, checked }),
        Err(e) => match reached.close() {
            Ok(()) => Err(e),
            Err(r) => Err(e.context(format!("removing {MAPPED} afterwards failed too: {r:#}"))),
        },
    }
}

/// The device the data partition's filesystem is read and written through,
/// with nothing mounted from it.
pub struct Reached {
    pub device: PathBuf,
    /// Whether the device was made for this, to read the partition
    /// decrypted, and goes again once it is done with.
    mapped: bool,
}

impl Reached {
    /// Take the device away again where it was made for this; the
    /// partition itself stays as it is.
    pub fn close(self) -> Result<()> {
        match self.mapped {
            true => dm::remove(MAPPED),
            false => Ok(()),
        }
    }
}

/// Reach the device the data partition's filesystem is read and written
/// through: the partition mapped decrypted, under the key the phone keeps
/// for it, where an entry of its table has it encrypted whole, and the
/// partition itself where none has.
fn reach(keys: Option<&KeyMint>, entries: &[Entry]) -> Result<Reached> {
    let device = skyward_block::fstab::device(&entries[0])?;
    let Some((entry, encryption)) = encryption::whole(entries)? else {
        return Ok(Reached { device: PathBuf::from(device), mapped: false });
    };
    let key = storage_key(key_service(keys)?, entry, &encryption)?;
    let sectors = skyward_block::size_bytes(&device)? / 512;
    let mapped = dm::create(MAPPED, &[target(&device, sectors, &key, &encryption)], false)?;
    Ok(Reached { device: mapped, mapped: true })
}

/// Reach the data partition's filesystem without mounting it, for it to be
/// repaired. The partition is to be closed, and what this gives is to be
/// closed again once done with.
pub fn reach_unmounted(keys: Option<&KeyMint>) -> Result<Reached> {
    anyhow::ensure!(!mount::is_mount_point(Path::new(MOUNT))? && dm::status(MAPPED)?.is_none(), "the data partition is open");
    reach(keys, &table()?)
}

/// Show the owner's shared storage at /sdcard; shown already, it stays.
fn show_owner_storage() -> Result<()> {
    let at = Path::new(SDCARD);
    if mount::is_mount_point(at)? {
        return Ok(());
    }
    mount::bind(&Path::new(SHARED_STORAGE).join(OWNER.to_string()), at)
}

/// Close what opening the partition opened, where the recovery opened it:
/// /sdcard, the partition's mount, and the device it is read through.
pub fn close() -> Result<()> {
    for at in [SDCARD, MOUNT] {
        if mount::is_mount_point(Path::new(at))? {
            mount::umount(Path::new(at))?;
        }
    }
    if dm::status(MAPPED)?.is_some() {
        dm::remove(MAPPED)?;
    }
    Ok(())
}

/// A user whose own files are still closed: who, and the kind of screen
/// lock they set in the phone's numbering. Only the owner is asked for
/// theirs; another user's own files stay closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closed {
    pub user: u32,
    pub lock: i32,
}

/// The data partition as far as it opens with nothing a user knows.
pub struct Opening {
    /// How it was mounted, where this mounted it rather than an earlier
    /// run of the recovery.
    pub mounted: Option<Opened>,
    /// The users whose own files are still closed, the owner first.
    pub closed: Vec<Closed>,
}

/// Open the data partition as far as it opens with nothing a user knows:
/// mount it where it is not mounted, let in the keys of the files that
/// belong to no one user and of each user's files readable before they
/// sign in, and open the own files of every user who set no screen lock.
/// `keys` is the phone's key service, which a partition the phone's table
/// has encrypted in neither way is opened without.
pub fn open_without_credential(keys: Option<&KeyMint>) -> Result<Opening> {
    let entries = table()?;
    let mounted = match mount::is_mount_point(Path::new(MOUNT))? {
        true => None,
        false => Some(open(keys, &entries)?),
    };
    // A phone whose table has no file of the partition encrypted reads
    // every name and every file as it is: there is no key to let in, and
    // nobody's own files stay closed. The owner's shared storage shows
    // once the system has made it, which it has not on a partition made
    // afresh that the phone has not started from yet.
    if !encryption::files(&entries) {
        if Path::new(SHARED_STORAGE).join(OWNER.to_string()).is_dir() {
            show_owner_storage()?;
        }
        return Ok(Opening { mounted, closed: Vec::new() });
    }
    let service = key_service(keys)?;
    open_shared(service)?;
    let mut closed = Vec::new();
    for user in open_users(service)? {
        let protector = protector(user)?;
        // A user the phone keeps no synthetic password blob for has set no
        // screen lock, and their files open with nothing typed at all. So
        // does a user whose record names no screen lock: the phone still
        // keeps a blob and a stand-in credential for them, but nothing is
        // typed to open it.
        let held = protector
            .as_ref()
            .and_then(|p| p.lock.as_ref())
            .filter(|l| l.kind != crate::user::Lock::NONE);
        match held {
            Some(lock) => closed.push(Closed { user, lock: lock.kind }),
            None => open_user_files_with(service, user, None, protector)?,
        }
    }
    Ok(Opening { mounted, closed })
}

/// Open the own files of `user` with what they typed at their screen lock;
/// give those still closed.
pub fn unlock(service: &KeyMint, closed: &[Closed], user: u32, credential: &[u8]) -> Result<Vec<Closed>> {
    open_user_files(service, user, Some(credential))?;
    Ok(closed.iter().filter(|c| c.user != user).cloned().collect())
}

/// Where the phone keeps the key for the files that are readable before
/// anyone signs in, and what it says about how those files are encrypted.
const SHARED_KEY: &str = "/data/unencrypted/key";
const SHARED_NAME: &str = "/data/unencrypted/ref";
const FILE_MODE: &str = "/data/unencrypted/mode";

/// Where the phone keeps each user's own keys.
const USER_KEYS: &str = "/data/misc/vold/user_keys";

/// Let in the key for the files that belong to no one user. Until it is
/// in, most of what the data partition holds reads as scrambled names.
fn open_shared(service: &KeyMint) -> Result<[u8; crate::fscrypt::NAME_BYTES]> {
    let mode = std::fs::read_to_string(FILE_MODE).with_context(|| format!("read {FILE_MODE}"))?;
    let wrapped = crate::fscrypt::hardware_wrapped(mode.trim());
    let raw = hardware_key(service, Path::new(SHARED_KEY), wrapped)?;
    let name = crate::fscrypt::add_key(Path::new(MOUNT), &raw, wrapped)?;
    let recorded = crate::fscrypt::recorded_name(Path::new(SHARED_NAME))?;
    if name != recorded {
        anyhow::bail!("the key in {SHARED_KEY} is not the one {SHARED_NAME} names");
    }
    Ok(name)
}

/// Which users the phone keeps keys for, in order.
fn users() -> Result<Vec<u32>> {
    let dir = Path::new(USER_KEYS).join("de");
    let mut users = Vec::new();
    for entry in std::fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry.with_context(|| format!("read {}", dir.display()))?.path();
        let Some(user) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.parse::<u32>().ok()) else { continue };
        users.push(user);
    }
    users.sort_unstable();
    Ok(users)
}

/// Let in the keys for the files of each user that are readable before
/// that user signs in, and give the users they belong to.
fn open_users(service: &KeyMint) -> Result<Vec<u32>> {
    let mode = std::fs::read_to_string(FILE_MODE).with_context(|| format!("read {FILE_MODE}"))?;
    let wrapped = crate::fscrypt::hardware_wrapped(mode.trim());
    let users = users()?;
    for user in &users {
        let dir = Path::new(USER_KEYS).join("de").join(user.to_string());
        let raw = hardware_key(service, &dir, wrapped)?;
        crate::fscrypt::add_key(Path::new(MOUNT), &raw, wrapped)?;
    }
    Ok(users)
}

/// Where a phone keeps what it needs to recover a user's own secret.
const PROTECTORS: &str = "/data/system_de";

/// Read what a user's own credential keeps their secret behind. A phone
/// may keep more than one blob for a user: Android keeps one for each
/// token some part of the phone was given to reach the secret with, and
/// HyperOS, once the owner changes one screen lock for another with a
/// fingerprint enrolled, keeps a second one for a while, so that the
/// credential before can still be used. Which of them the user's current
/// credential opens is the phone's own business, and it writes that down,
/// so this reads it rather than guess.
///
/// `None` where the phone keeps no synthetic password blob for the user at
/// all: a phone whose user has set no screen lock may keep none, and their
/// own files are then wrapped with no secret. Where the phone does record
/// a protector for the user, its blob being gone is a real loss, and is
/// said so rather than taken for no lock.
fn protector(user: u32) -> Result<Option<crate::user::Protector>> {
    let dir = blobs(user);
    if !dir.exists() {
        if let Some(recorded) = crate::locksettings::current_protector(Path::new(crate::locksettings::DATABASE), user)? {
            anyhow::bail!("the phone keeps user {user}'s secret behind the blob {recorded}, but the folder {} is gone", dir.display());
        }
        return Ok(None);
    }
    let mut ids = Vec::new();
    for entry in std::fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry.with_context(|| format!("read {}", dir.display()))?.path();
        if path.extension().is_some_and(|e| e == "spblob")
            && let Some(id) = path.file_stem().and_then(|s| s.to_str())
        {
            ids.push(id.to_string());
        }
    }
    let id = match crate::locksettings::current_protector(Path::new(crate::locksettings::DATABASE), user)? {
        Some(recorded) => {
            anyhow::ensure!(
                ids.contains(&recorded),
                "the phone keeps user {user}'s secret behind the blob {recorded}, which is not among the {} in {}",
                ids.len(),
                dir.display()
            );
            recorded
        }
        // Where the phone records none, only a blob that is alone is
        // beyond doubt the user's.
        None => match &ids[..] {
            [only] => only.clone(),
            _ => anyhow::bail!(
                "{} holds {} of the user's blobs, and the phone records none of them as the one the user's own credential opens",
                dir.display(),
                ids.len()
            ),
        },
    };
    // A user who has set a screen lock has what the phone recorded about
    // it beside the blob; a user who has set none has a record whose own
    // numbering calls that `Lock::NONE`. Keep the record either way: even
    // a user who set no lock has a stand-in credential enrolled with the
    // secure world, and the key it holds for the blob asks for the note
    // that enrolment writes.
    let recorded = dir.join(format!("{id}.pwd"));
    let lock = match recorded.exists() {
        true => Some(crate::user::Lock::of(
            &std::fs::read(&recorded).with_context(|| format!("read {}", recorded.display()))?,
        )?),
        false => None,
    };
    // A phone with a weaver records the slot it keeps for the blob; any
    // other keeps the bytes the blob is bound to beside it.
    let slot = dir.join(format!("{id}.weaver"));
    let bound = match slot.exists() {
        true => Bound::Weaver(crate::user::weaver_slot(&std::fs::read(&slot).with_context(|| format!("read {}", slot.display()))?)?),
        false => Bound::Secdiscardable(
            std::fs::read(dir.join(format!("{id}.secdis"))).with_context(|| format!("read what the blob in {} is bound to", dir.display()))?,
        ),
    };
    Ok(Some(crate::user::Protector {
        blob: std::fs::read(dir.join(format!("{id}.spblob"))).with_context(|| format!("read the blob in {}", dir.display()))?,
        bound,
        id,
        lock,
    }))
}

/// Which of the secure world's slots a user's enrolments sit in. What the
/// user types is enrolled a hundred thousand above their own number,
/// keeping it apart from the enrolments made before phones kept
/// credentials this way; the secret behind it is enrolled under the
/// number itself.
const TYPED_SLOT: u32 = 100_000;

/// What the phone calls the enrolment of a user's own secret, among the
/// blobs it keeps for that user.
const BLOBS: &str = "spblob";

/// Where a user's blobs are.
fn blobs(user: u32) -> PathBuf {
    Path::new(PROTECTORS).join(user.to_string()).join(BLOBS)
}

/// How long the nonce and the check are on everything the key service
/// encrypts.
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;

/// The ways a user's own (CE) files are tried, in the order they are
/// tried. The order is the strategy, and it is the same on every phone:
/// what differs between builds is which of them the phone's key answers
/// to, not which is asked first.
///
/// 1. [`CeStrategy::HardwareOnly`] — the key wrapped by the key service
///    alone, with nothing the user knows. Some builds bind no secret to
///    it at all, and those open here without asking for one.
/// 2. [`CeStrategy::NoSecret`] — no synthetic password blob is kept for
///    the user, whose key is wrapped with no secret.
/// 3. [`CeStrategy::Protector`] — the blob chain: the secret the blob is
///    closed with, from weaver or from the credential stretched and bound
///    to its secdiscardable, carrying the gatekeeper's note where the key
///    asks for one.
///
/// A later way is tried only where the earlier one failed, and the
/// failure is logged by its class (see [`failure_class`]) before moving
/// on: a chain that swallows why each link failed cannot be told apart
/// from one that was never tried, which is how a regression on one build
/// hides behind a success on another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CeStrategy {
    HardwareOnly,
    NoSecret,
    Protector,
}

impl CeStrategy {
    fn said(self) -> &'static str {
        match self {
            CeStrategy::HardwareOnly => "hardware-only",
            CeStrategy::NoSecret => "no-secret",
            CeStrategy::Protector => "protector chain",
        }
    }
}

/// Which generation of Android the installed system is, as far as this
/// recovery supports telling them apart. thyme is supported on A11, A12,
/// and A13; anything else is `Unknown` and takes the same safe order,
/// with no generation's behaviour assumed of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Generation {
    A11,
    A12,
    A13,
    Unknown,
}

impl Generation {
    fn said(self) -> &'static str {
        match self {
            Generation::A11 => "Android 11",
            Generation::A12 => "Android 12",
            Generation::A13 => "Android 13",
            Generation::Unknown => "an unrecognised Android generation",
        }
    }
}

/// The generation an SDK level names. The VNDK version is no signal for
/// it, however the two number the same generations on a phone whose
/// vendor was updated with its system: thyme's Android 13 system still
/// names VNDK v30, its vendor never having been updated past Android
/// 11's, so a generation read from the VNDK version would call that
/// system Android 11 and select the wrong row. The VNDK version is kept
/// for what it does name — which bundle of libraries the partitions were
/// built against — and where the SDK level could not be read the
/// generation is `Unknown`, which takes the safe common order with no
/// generation's behaviour assumed of it.
fn generation_of(sdk: Option<u32>, _vndk: Option<u32>) -> Generation {
    match sdk {
        Some(30) => Generation::A11,
        Some(31 | 32) => Generation::A12,
        Some(33) => Generation::A13,
        _ => Generation::Unknown,
    }
}

/// One row of the CE policy table: what a generation is expected to need,
/// and what is known about its key service. The order the ways are tried
/// in is [`CE_ORDER`] for every row today — identification selects the
/// expectation the log is read against, not a different chain — so a
/// generation whose expectation is wrong still opens by the next way, and
/// the log shows which. A row gains its own order only where a phone of
/// that generation has shown one is needed.
struct CePolicy {
    generation: Generation,
    /// The way that generation's key is expected to open by, where one
    /// has been shown on a phone. `None` is a reserved row: the place is
    /// held, and nothing is assumed.
    expected: Option<CeStrategy>,
    /// What that generation's key service is, as far as it is known.
    key_service: &'static str,
}

/// The order every generation's CE ways are tried in: hardware-only
/// first, then whichever of no-secret or the protector chain the phone
/// keeps (see [`after_hardware_only`]).
const CE_ORDER: [CeStrategy; 3] = [CeStrategy::HardwareOnly, CeStrategy::NoSecret, CeStrategy::Protector];

/// The CE policy table, one row per supported generation.
const CE_POLICIES: [CePolicy; 4] = [
    CePolicy {
        generation: Generation::A11,
        // The A11 baseline opens by the protector chain, gatekeeper note
        // and all; that chain is kept exactly as it is.
        expected: Some(CeStrategy::Protector),
        key_service: "HIDL keymaster@4.0",
    },
    CePolicy {
        generation: Generation::A12,
        // No A12 phone has been through this yet. What is known is that
        // A12 is of A13's kind, not A11's: its system carries keystore2
        // and the compat libraries over the same HIDL keymaster@4.0
        // vendor, as A13's does, where A11's system carries neither. So
        // the expectation is A13's — hardware-only first — with the
        // protector token chain kept behind it in the common order where
        // that fails. This is to be confirmed, and the row filled in from
        // what it shows, on an A12 phone; until then the log says which
        // way opened it, so that run settles it.
        expected: Some(CeStrategy::HardwareOnly),
        key_service: "HIDL keymaster@4.0 read back through keystore2 compat, as A13 (not yet shown on an A12 phone)",
    },
    CePolicy {
        generation: Generation::A13,
        // Shown on the phone: the CE key is wrapped by the hardware
        // alone, with no authentication bound to it.
        expected: Some(CeStrategy::HardwareOnly),
        key_service: "HIDL keymaster@4.0 read back through keystore2 compat (the installed system's where it carries one, the base image's as a fallback)",
    },
    CePolicy {
        generation: Generation::Unknown,
        expected: None,
        key_service: "whatever the phone declares",
    },
];

fn ce_policy(generation: Generation) -> &'static CePolicy {
    CE_POLICIES.iter().find(|p| p.generation == generation).expect("every generation has a policy row")
}

/// What the installed system says about itself, read from its own
/// property files: its SDK level and the VNDK version it names. The
/// recovery's own properties are the base image's, which is another
/// generation's, and are never read for this. A file that is not there
/// (its partition not mounted yet) simply does not answer.
struct Identification {
    sdk: Option<u32>,
    vndk: Option<u32>,
    generation: Generation,
}

fn identify() -> Identification {
    const FILES: [&str; 6] = [
        "/mnt/system/system/build.prop",
        "/vendor/default.prop",
        "/vendor/build.prop",
        "/mnt/system/system_ext/etc/build.prop",
        "/mnt/product/etc/build.prop",
        "/odm/etc/build.prop",
    ];
    let (mut sdk, mut vndk) = (None, None);
    for file in FILES {
        let Ok(text) = std::fs::read_to_string(file) else { continue };
        sdk = sdk.or_else(|| prop_number(&text, "ro.build.version.sdk"));
        vndk = vndk.or_else(|| prop_number(&text, "ro.vndk.version"));
        if sdk.is_some() && vndk.is_some() {
            break;
        }
    }
    Identification { sdk, vndk, generation: generation_of(sdk, vndk) }
}

/// The number a property file gives `name`, where it gives one.
fn prop_number(text: &str, name: &str) -> Option<u32> {
    text.lines().find_map(|line| line.trim().strip_prefix(name)?.strip_prefix('=')?.trim().parse().ok())
}

/// Say what was identified and which policy row it selected, before any
/// way is tried: the generation, the numbers it was read from, the key
/// service actually reached, and the way that generation is expected to
/// open by. Where the SDK level could not be read, that is said too, and
/// that the VNDK version was not taken for the generation: it names the
/// library bundle, and on this phone it names an older generation than
/// the system is. No credential, secret, or note is part of this.
fn log_identification(user: u32, service: &KeyMint) {
    let id = identify();
    let policy = ce_policy(id.generation);
    eprintln!(
        "user {user}'s own files: installed system is {} (sdk {:?}, vndk {:?}), key service reached is {}; CE policy for {} expects {} ({}), trying {} first, then the protector token chain or no-secret way the phone keeps",
        id.generation.said(),
        id.sdk,
        id.vndk,
        service.kind_said(),
        id.generation.said(),
        policy.expected.map_or("no particular way yet", CeStrategy::said),
        policy.key_service,
        CE_ORDER[0].said(),
    );
    if id.sdk.is_none() {
        eprintln!(
            "user {user}'s own files: the installed system's SDK level could not be read, so its generation is unknown and the safe common order is used; vndk {:?} is a library-path signal only and was not taken for the generation",
            id.vndk
        );
    }
}

/// Which way follows the hardware-only try, from whether the phone keeps
/// a synthetic password blob for the user.
fn after_hardware_only(has_protector: bool) -> CeStrategy {
    match has_protector {
        true => CeStrategy::Protector,
        false => CeStrategy::NoSecret,
    }
}

/// What kind of failure ended a try, for the log. Only the class is
/// logged, never the failure's own words: those can carry a dump of the
/// call that was made, and a log that is exported for diagnosis must not
/// carry key material, tokens, or what a user typed. The class is enough
/// to tell the failures that matter apart — above all `-26`, which the
/// key service gives both where no note was carried and where the note
/// it was shown does not check, so it is recorded as the refusal it is
/// and never read as proof of either.
fn failure_class(e: &anyhow::Error) -> String {
    if let Some(code) = skyward_binder::status::refused_with(e) {
        return service_refusal(code);
    }
    for cause in e.chain() {
        if cause.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) {
            return "a file the try needs is not there".to_string();
        }
        let said = cause.to_string();
        if said.contains("has to be renewed") {
            return service_refusal(-62);
        }
        // The older key service's refusals arrive as words, not as the
        // binder fault the newer one's do.
        if let Some(rest) = said.strip_prefix("the key service refused the call with its error ")
            && let Ok(code) = rest.trim().parse::<i32>()
        {
            return service_refusal(code);
        }
    }
    "another failure".to_string()
}

/// A key service refusal, by its number, in words that say no more than
/// the number does.
fn service_refusal(code: i32) -> String {
    match code {
        -26 => "the key service refused with -26 (user not authenticated; it does not say whether a note was missing or did not check)".to_string(),
        -62 => "the key service refused with -62 (the key has to be renewed for the firmware running now)".to_string(),
        other => format!("the key service refused with {other}"),
    }
}

/// Say how a CE try went: which user, which way, and where it failed the
/// class of the failure. Nothing a user typed, no secret, and no note is
/// ever part of this.
fn log_ce(user: u32, strategy: CeStrategy, outcome: &str) {
    eprintln!("user {user}'s own files, {}: {outcome}", strategy.said());
}

/// Let in the key for a user's own files. `credential` is what the user
/// would type at their screen lock; a user who has set none needs none.
/// The owner's files open, their shared storage shows at /sdcard.
fn open_user_files(service: &KeyMint, user: u32, credential: Option<&[u8]>) -> Result<()> {
    let protector = protector(user)?;
    open_user_files_with(service, user, credential, protector)
}

/// Open a user's own files with their protector read already: `None` where
/// the phone keeps no synthetic password blob for them, whose files are
/// wrapped with no secret at all. A user the phone records no screen lock
/// for still has a blob, and the key the secure world keeps for it still
/// asks for the note its credential service writes for the stand-in
/// credential the phone enrolled in place of one.
fn open_user_files_with(service: &KeyMint, user: u32, credential: Option<&[u8]>, protector: Option<crate::user::Protector>) -> Result<()> {
    log_identification(user, service);
    // Strategy 1, hardware-only: a key the phone keeps wrapped by its key
    // service alone opens without anything the user knows, and some
    // builds bind no secret to it at all. It is tried first, so a phone
    // that needs no secret is opened without asking for one; the ways
    // below are for the keys that do, and they stay for the builds whose
    // key is bound to a secret. Why this try failed is logged before
    // falling through, not swallowed.
    match open_files_by_hardware(service, user) {
        Ok(()) => {
            log_ce(user, CeStrategy::HardwareOnly, "opened");
            return Ok(());
        }
        Err(e) => log_ce(user, CeStrategy::HardwareOnly, &format!("did not open ({}); trying the next way", failure_class(&e))),
    }

    let Some(protector) = protector else {
        anyhow::ensure!(credential.is_none(), "user {user} has no synthetic password on the phone, and nothing typed opens their files");
        // Strategy 2, no-secret.
        let opened = open_files_without_secret(service, user);
        match &opened {
            Ok(()) => log_ce(user, after_hardware_only(false), "opened"),
            Err(e) => log_ce(user, after_hardware_only(false), &format!("did not open ({})", failure_class(e))),
        }
        return opened;
    };
    // Strategy 3, the protector chain, below.
    let none = protector.lock.as_ref().is_some_and(|l| l.kind == crate::user::Lock::NONE);
    anyhow::ensure!(!none || credential.is_none(), "user {user} has set no screen lock, and nothing typed opens their files");

    let held = crate::keystore2::key_blob(Path::new(crate::keystore2::DATABASE), &protector.key_alias())?;
    let content = crate::user::content(&protector.blob)?;
    anyhow::ensure!(content.len() >= NONCE_BYTES + TAG_BYTES, "the user's blob is too short to hold anything");
    let (nonce, body) = content.split_at(NONCE_BYTES);

    // The secret the blob's software layer is closed with, and the note
    // the key service asks to see, in the forms a phone may write them.
    // A real screen lock has one form, already proved on the phone; a
    // user who set none has a few, tried in the order the phone writes
    // them, so a wrong guess costs nothing.
    let mut last: Option<anyhow::Error> = None;
    let tries = candidates(user, &protector, credential, none)?;
    let ways = tries.len();
    let noted = tries.iter().filter(|c| c.note.is_some()).count();
    for (at, candidate) in tries.into_iter().enumerate() {
        let (secret, note, kind) = (candidate.secret, candidate.note, candidate.kind);
        let inner = match service.gcm_decrypt(&held, &[], nonce, body, note.as_ref()) {
            Ok(inner) => inner,
            Err(why) => {
                eprintln!(
                    "user {user}'s own files, {} way {}/{ways} ({kind}): did not open ({})",
                    CeStrategy::Protector.said(),
                    at + 1,
                    failure_class(&why)
                );
                last = Some(why);
                continue;
            }
        };
        let synthetic = match crate::user::open_inner(&secret, &inner) {
            Ok(synthetic) => synthetic,
            Err(why) => {
                eprintln!(
                    "user {user}'s own files, {} way {}/{ways} ({kind}): the blob opened but what it holds did not ({})",
                    CeStrategy::Protector.said(),
                    at + 1,
                    failure_class(&why)
                );
                last = Some(why);
                continue;
            }
        };
        log_ce(user, CeStrategy::Protector, &format!("opened by way {}/{ways} ({kind})", at + 1));
        return finish_user_files(service, user, &crate::user::file_secret(&synthetic));
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("the phone keeps no way of opening the user's blob")))
        .context(format!(
            "open what the secure world holds the user's blob closed with ({ways} ways, {noted} carrying the secure world's note)"
        ))
}

/// One way a user's blob may be opened: the software secret it is closed
/// with, the note the key service is shown where one is carried, and what
/// the way is called in the log. The name carries no secret and no note;
/// it exists so a failure says which way failed, not only that one did.
struct Candidate {
    secret: Vec<u8>,
    note: Option<Token>,
    kind: &'static str,
}

/// The ways a user's blob may be opened, in the order they are tried.
/// A screen lock the user set has one: what they typed, stretched as the
/// phone recorded, and the note its credential service wrote for it. A
/// user who set none has the stand-in credential the phone enrolled, at
/// each slot it may have used, and a key bound to no note at all.
fn candidates(user: u32, protector: &crate::user::Protector, credential: Option<&[u8]>, none: bool) -> Result<Vec<Candidate>> {
    // A record of a screen lock the user set, where there is one. A
    // record that names no lock is kept separately below, for the
    // stand-in credential the phone enrolled in its place.
    let lock = protector.lock.as_ref().filter(|l| l.kind != crate::user::Lock::NONE);
    let stretched = match lock {
        Some(lock) => {
            let typed = credential.with_context(|| format!("user {user} has set a screen lock, and their files do not open without it"))?;
            lock.stretched(typed).context("stretch the credential")?
        }
        None => crate::user::stretched_without_credential(),
    };
    match &protector.bound {
        // The weaver checks the credential itself, and gives back the
        // value the secret is bound to only for the right one. The key
        // holding the secret is then guarded by nothing else.
        Bound::Weaver(slot) => {
            let binder = Binder::open()?;
            let weaver = Weaver::open(&binder)?;
            let key = crate::user::weaver_key(&stretched, weaver.config()?.key_bytes)?;
            let value = weaver.read(*slot, &key)?;
            Ok(vec![Candidate { secret: crate::user::weaver_protector_secret(&stretched, &value), note: None, kind: "weaver" }])
        }
        Bound::Secdiscardable(secdiscardable) => {
            let mut out = Vec::new();
            if none {
                // A user who set no screen lock still has a stand-in
                // credential enrolled with the secure world, and the key
                // it keeps for the blob asks for the note that enrolment
                // writes. What the phone stretched in place of a real
                // credential is "default-password": some keep it as it
                // stands, others stretch it with the salt and cost they
                // recorded beside the blob, and a few stretch an empty
                // credential. All lead to the same secret where the phone
                // agrees with itself, so try each rather than guess which
                // one this phone wrote.
                let Some(lock) = protector.lock.as_ref() else {
                    anyhow::bail!("user {user} is recorded as having no screen lock, with nothing recorded beside their blob");
                };
                let mut stretches = vec![stretched];
                for credential in [crate::user::NO_CREDENTIAL, &b""[..]] {
                    if let Ok(other) = lock.stretched(credential)
                        && !stretches.contains(&other)
                    {
                        stretches.push(other);
                    }
                }
                for s in &stretches {
                    let secret = crate::user::protector_secret(s, secdiscardable);
                    let password = crate::user::gatekeeper_password(s);
                    for slot in [TYPED_SLOT + user, user] {
                        let note = (|| -> Result<Token> {
                            let (binder, hardware) = (Binder::open()?, Binder::hardware()?);
                            Gatekeeper::open(&binder, &hardware)?.verify(slot, &lock.enrolled, &password)
                        })();
                        if let Ok(note) = note {
                            out.push(Candidate {
                                secret: secret.clone(),
                                note: Some(note),
                                kind: "stand-in credential with the gatekeeper's note",
                            });
                        }
                    }
                    // A key the secure world did not bind to a note is
                    // tried last; carrying no note is refused by a key
                    // that asks for one, but works where none is asked.
                    out.push(Candidate { secret, note: None, kind: "stand-in credential without a note" });
                }
            } else if let Some(lock) = lock {
                // The key holding this user's secret is guarded by the
                // screen lock, so the secure world has to be shown the
                // credential itself before it will use that key. The
                // note it writes for a right answer is what the key
                // service then asks to see before it hands the key over.
                let secret = crate::user::protector_secret(&stretched, secdiscardable);
                let (binder, hardware) = (Binder::open()?, Binder::hardware()?);
                let note = Gatekeeper::open(&binder, &hardware)?.verify(
                    TYPED_SLOT + user,
                    &lock.enrolled,
                    &crate::user::gatekeeper_password(&stretched),
                )?;
                // A key the secure world did not bind to a note is tried
                // beside it: some builds keep the user's key open to a call
                // that carries none at all.
                out.push(Candidate { secret: secret.clone(), note: Some(note), kind: "screen lock with the gatekeeper's note" });
                out.push(Candidate { secret, note: None, kind: "screen lock without a note" });
            } else {
                // The phone kept no record of a screen lock beside the
                // blob at all; its key asks for no note.
                out.push(Candidate {
                    secret: crate::user::protector_secret(&stretched, secdiscardable),
                    note: None,
                    kind: "no lock recorded, without a note",
                });
            }
            Ok(out)
        }
    }
}

/// Let in the key for a user's own files where the phone keeps that key
/// wrapped by its key service alone, which needs nothing the user knows.
fn open_files_by_hardware(service: &KeyMint, user: u32) -> Result<()> {
    let dir = Path::new(USER_KEYS).join("ce").join(user.to_string()).join("current");
    let stored = StoredKey::load(&dir).with_context(|| format!("read the key in {}", dir.display()))?;
    let raw = stored.unwrap(Unwrap::Hardware(service)).with_context(|| format!("unwrap the key in {}", dir.display()))?;
    let mode = std::fs::read_to_string(FILE_MODE).with_context(|| format!("read {FILE_MODE}"))?;
    let wrapped = crate::fscrypt::hardware_wrapped(mode.trim());
    let raw = match wrapped {
        true => service.ephemeral_storage_key(&raw).with_context(|| format!("make the key in {} usable now", dir.display()))?,
        false => raw,
    };
    crate::fscrypt::add_key(Path::new(MOUNT), &raw, wrapped)?;
    if user == OWNER {
        show_owner_storage()?;
    }
    Ok(())
}

/// Let in the key for a user's own files once their synthetic password
/// has been recovered, and show the owner's shared storage at /sdcard.
fn finish_user_files(service: &KeyMint, user: u32, file_secret: &[u8]) -> Result<()> {
    let mode = std::fs::read_to_string(FILE_MODE).with_context(|| format!("read {FILE_MODE}"))?;
    let wrapped = crate::fscrypt::hardware_wrapped(mode.trim());
    let dir = Path::new(USER_KEYS).join("ce").join(user.to_string()).join("current");
    let stored = StoredKey::load(&dir).with_context(|| format!("read the key in {}", dir.display()))?;
    // A phone may keep the key wrapped by its key service rather than by a
    // secret, writing the service's own blob beside it. That wrapping takes
    // no secret, so it is tried where the secret does not open the key, the
    // same way a user the phone keeps no blob for is opened.
    let raw = match stored.unwrap(Unwrap::<KeyMint>::Secret(file_secret)) {
        Ok(raw) => raw,
        Err(why) if stored.key_blob().is_some() => stored.unwrap(Unwrap::Hardware(service)).with_context(|| {
            format!("unwrap the key in {} with the key service, after the secret did not open it ({why:#})", dir.display())
        })?,
        Err(why) => return Err(why).with_context(|| format!("unwrap the key in {}", dir.display())),
    };
    let raw = match wrapped {
        true => service.ephemeral_storage_key(&raw).with_context(|| format!("make the key in {} usable now", dir.display()))?,
        false => raw,
    };
    crate::fscrypt::add_key(Path::new(MOUNT), &raw, wrapped)?;
    if user == OWNER {
        show_owner_storage()?;
    }
    Ok(())
}

/// Let in the key for the own files of a user the phone keeps no synthetic
/// password blob for: a user who has set no screen lock, whose key is
/// wrapped with no secret at all. Where the wrapping was made by the key
/// service rather than in software, that is tried as well. The owner's
/// shared storage shows at /sdcard.
fn open_files_without_secret(service: &KeyMint, user: u32) -> Result<()> {
    let mode = std::fs::read_to_string(FILE_MODE).with_context(|| format!("read {FILE_MODE}"))?;
    let wrapped = crate::fscrypt::hardware_wrapped(mode.trim());
    let dir = Path::new(USER_KEYS).join("ce").join(user.to_string()).join("current");
    let stored = StoredKey::load(&dir).with_context(|| format!("read the key in {}", dir.display()))?;
    let raw = match stored.unwrap(Unwrap::<KeyMint>::Secret(&[])) {
        Ok(raw) => raw,
        Err(why) if stored.key_blob().is_some() => stored
            .unwrap(Unwrap::Hardware(service))
            .map_err(|again| why.context(format!("unwrap the key in {} with no secret ({again:#})", dir.display())))?,
        Err(why) => return Err(why).with_context(|| format!("unwrap the key in {} with no secret", dir.display())),
    };
    let raw = match wrapped {
        true => service.ephemeral_storage_key(&raw).with_context(|| format!("make the key in {} usable now", dir.display()))?,
        false => raw,
    };
    crate::fscrypt::add_key(Path::new(MOUNT), &raw, wrapped)?;
    if user == OWNER {
        show_owner_storage()?;
    }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hardware_only_try_is_followed_by_the_way_the_phone_keeps() {
        assert_eq!(after_hardware_only(true), CeStrategy::Protector);
        assert_eq!(after_hardware_only(false), CeStrategy::NoSecret);
    }

    #[test]
    fn a_generation_is_named_by_its_sdk_alone() {
        assert_eq!(generation_of(Some(30), None), Generation::A11);
        assert_eq!(generation_of(Some(31), None), Generation::A12);
        assert_eq!(generation_of(Some(32), None), Generation::A12);
        assert_eq!(generation_of(Some(33), None), Generation::A13);
        assert_eq!(generation_of(Some(34), None), Generation::Unknown, "A14 is not this round's to assume");
        // thyme's A13 system names VNDK v30, its vendor never updated:
        // the VNDK version must not pull it back to A11.
        assert_eq!(generation_of(Some(33), Some(30)), Generation::A13, "an A13 system with VNDK v30 is A13, not A11");
        assert_eq!(generation_of(Some(31), Some(30)), Generation::A12);
        // And with no SDK level read, the VNDK version names nothing:
        // the generation is unknown and takes the safe common order,
        // whatever bundle of libraries the partitions were built against.
        assert_eq!(generation_of(None, Some(30)), Generation::Unknown, "VNDK v30 alone does not make an A11");
        assert_eq!(generation_of(None, Some(33)), Generation::Unknown, "VNDK v33 alone does not make an A13");
        assert_eq!(generation_of(None, None), Generation::Unknown);
        assert_eq!(ce_policy(generation_of(None, Some(30))).expected, None, "an unknown generation assumes no way");
    }

    #[test]
    fn every_supported_generation_has_a_policy_row_and_a12_is_as_a13() {
        for generation in [Generation::A11, Generation::A12, Generation::A13, Generation::Unknown] {
            assert_eq!(ce_policy(generation).generation, generation);
        }
        assert_eq!(ce_policy(Generation::A11).expected, Some(CeStrategy::Protector), "the A11 token chain is the baseline");
        assert_eq!(ce_policy(Generation::A13).expected, Some(CeStrategy::HardwareOnly));
        // A12 carries keystore2 compat over the HIDL vendor, as A13
        // does: hardware-only is expected first, to be confirmed on an
        // A12 phone, and the token chain stays behind it either way.
        assert_eq!(ce_policy(Generation::A12).expected, Some(CeStrategy::HardwareOnly), "A12 is expected as A13, not as A11");
        assert_eq!(CE_ORDER[0], CeStrategy::HardwareOnly, "hardware-only is tried first for every generation");
        assert!(CE_ORDER.contains(&CeStrategy::Protector), "the token chain stays in the order as the fallback");
    }

    #[test]
    fn a_property_is_read_by_its_whole_name() {
        let text = "ro.build.version.sdk=33\nro.vndk.version=33\nro.build.version.sdk_int=33\n";
        assert_eq!(prop_number(text, "ro.build.version.sdk"), Some(33));
        assert_eq!(prop_number(text, "ro.vndk.version"), Some(33));
        assert_eq!(prop_number(text, "ro.build.version.release"), None);
        assert_eq!(prop_number("ro.vndk.version=current\n", "ro.vndk.version"), None);
    }

    #[test]
    fn a_refusal_is_classified_by_its_number_and_no_more() {
        let refused = anyhow::anyhow!("the key service refused the call with its error -26");
        let class = failure_class(&refused);
        assert!(class.contains("-26"), "{class}");
        assert!(class.contains("does not say"), "-26 is not read as proof of either cause: {class}");

        let renewed = anyhow::anyhow!("the key was made under an older build and has to be renewed");
        assert!(failure_class(&renewed).contains("-62"));

        let other = anyhow::anyhow!("the key service refused the call with its error -33");
        assert_eq!(failure_class(&other), "the key service refused with -33");
    }

    #[test]
    fn a_missing_file_and_an_unknown_failure_are_their_own_classes() {
        let missing = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::NotFound)).context("read the key");
        assert!(failure_class(&missing).contains("not there"));
        assert_eq!(failure_class(&anyhow::anyhow!("something else")), "another failure");
    }
}
