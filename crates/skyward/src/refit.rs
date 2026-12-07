//! Rebuilding the phone's own boot image around this recovery's ramdisk, on
//! a thread of its own so the page the button was pressed on stays live: the
//! boot partition is 192 MiB and reading it whole, laying the image out again
//! and writing it back takes long enough that doing it in the loop leaves the
//! screen frozen for as long as it runs.

use anyhow::{anyhow, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::RawFd;
use std::path::Path;

use crate::ui::{FINAL_RAMDISK_GZ, SELF_IMG};
use skyward_bootimg::{Compression, Ramdisk};

/// Why the donor's kernel cannot be made to carry this recovery's ramdisk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Donor {
    /// The kernel holds the switch name that skips the ramdisk more than
    /// once, so which of them is the switch cannot be told. A kernel that
    /// holds it once is made to read the ramdisk instead, by that name.
    SkipsRamdisk,
    /// The kernel was built without the switch that reads the ramdisk at
    /// all, so it unpacks none whatever it is handed.
    NeverReadsRamdisk,
}

/// The two switch names `init/do_mounts.c` registers, which are separate
/// `__setup()` handlers compiled into the kernel's string table. The one
/// that reads a ramdisk is `want_initramfs`; the one that never reads one
/// is `skip_initramfs`.
const WANT: &[u8] = b"want_initramfs";
const SKIP: &[u8] = b"skip_initramfs";

/// Where a kernel's own switch names lie in it, by case as the kernel was
/// built with them: the string table holds the spelling the build used.
fn places(kernel: &[u8], needle: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(found_at) = kernel[at..].windows(needle.len()).position(|w| w.eq_ignore_ascii_case(needle)) {
        let start = at + found_at;
        found.push(start);
        at = start + 1;
    }
    found
}

impl Donor {
    /// What the kernel holds, by the two switch names `init/do_mounts.c`
    /// registers: `want_initramfs` and `skip_initramfs` are separate
    /// `__setup()` handlers compiled into the kernel's string table, so
    /// neither the bootloader nor a boot image's command line overrides
    /// what the kernel was built with.
    pub fn of(kernel: &[u8]) -> Option<Donor> {
        if !places(kernel, SKIP).is_empty() {
            return Some(Donor::SkipsRamdisk);
        }
        if places(kernel, WANT).is_empty() {
            return Some(Donor::NeverReadsRamdisk);
        }
        None
    }
}

/// What a kernel needs before this recovery's ramdisk can be written beside
/// it: the switch that reads a ramdisk in place of the one that never does.
pub enum Reads {
    /// The kernel already reads a ramdisk, and is kept as it is.
    Already,
    /// The kernel was built to skip the ramdisk, and its one switch name is
    /// rewritten to the one that reads it, at this offset. The two names are
    /// the same length, so nothing else in the kernel moves.
    Rewritten(usize),
}

/// Make `kernel` one that reads the ramdisk written beside it, where it was
/// built to skip it.
///
/// A kernel built to skip the ramdisk holds `skip_initramfs` in its string
/// table where a kernel that reads one holds `want_initramfs`; both are
/// `__setup()` handlers of `init/do_mounts.c`, and the names are the same
/// length, so a kernel of the one sort becomes a kernel of the other by the
/// four bytes of that name alone. Nothing else in it changes: its code, its
/// module interface and every offset into it stay as they were, so the
/// modules the phone's vendor partition carries for it still load.
///
/// The phone's own boot images show both sorts: a package's untouched image
/// is built to skip the ramdisk, and the same package's image patched for
/// root holds the name that reads it, the two differing by those four bytes
/// alone. A kernel that holds neither name was built without the switch at
/// all and is refused, and so is one that holds the name to skip more than
/// once, where which of them is the handler cannot be told.
pub fn reads_ramdisk(kernel: &mut [u8]) -> Result<Reads, Donor> {
    if !places(kernel, WANT).is_empty() {
        return Ok(Reads::Already);
    }
    let skips = places(kernel, SKIP);
    let [at] = skips[..] else {
        // No name at all is a kernel built without the switch; more than
        // one name to skip is one whose handler cannot be told from the
        // rest of its strings.
        return Err(if skips.is_empty() { Donor::NeverReadsRamdisk } else { Donor::SkipsRamdisk });
    };
    // The four bytes of the name, spelled as the kernel holds them, so the
    // rest of the name stays as the build wrote it.
    kernel[at..at + 4].copy_from_slice(b"want");
    Ok(Reads::Rewritten(at))
}

/// What the thread tells once it is done.
pub enum Event {
    /// The image is at `SELF_IMG`, ready for the installer to write into the
    /// boot partition. The other slot holds the very same kernel, so the one
    /// image goes to both.
    Built { both_slots: bool },
    /// The image could not be built, and why.
    Failed(String),
    /// The phone's own boot image holds a kernel that would not read the
    /// ramdisk this rebuild puts beside it, so writing it back would leave
    /// the recovery unreachable. The page says which and what to do.
    Donor(Donor),
}

pub struct Worker {
    worker: skyward_sys::worker::Worker<Event>,
}

impl Worker {
    /// Start rebuilding on a thread of its own. The work needs nothing from
    /// the pages, so it starts with nothing handed over.
    pub fn start() -> Result<Worker> {
        let worker = skyward_sys::worker::Worker::start("refit", move |teller| {
            let told = match build() {
                Ok(both_slots) => Event::Built { both_slots },
                Err(RefitError::Donor(which)) => Event::Donor(which),
                Err(RefitError::Other(e)) => Event::Failed(format!("{e:#}")),
            };
            teller.tell(told);
        })?;
        Ok(Worker { worker })
    }

    /// Readable while events wait.
    pub fn fd(&self) -> RawFd {
        self.worker.fd()
    }

    /// The events since the last call.
    pub fn events(&self) -> Vec<Event> {
        self.worker.events()
    }
}

/// Why a rebuild ended without an image: the donor's kernel would not read
/// the ramdisk, which the page has to say in the language it speaks, or
/// anything else, which goes to the screen as the system words it.
pub enum RefitError {
    Donor(Donor),
    Other(anyhow::Error),
}

impl From<anyhow::Error> for RefitError {
    fn from(e: anyhow::Error) -> RefitError {
        RefitError::Other(e)
    }
}

/// Rebuild the phone's own boot image around this recovery's ramdisk, into
/// the recovery service's own folder where the installer reads it. The
/// ramdisk a flash of the boot partition leaves is carried in the running
/// ramdisk; the phone's own boot image is the donor whose kernel and header
/// are kept, so the result is what a flash of the boot partition from a
/// computer would leave, and the tempboot carries no second kernel.
fn build() -> Result<bool, RefitError> {
    let slot = skyward_vab::current_slot()?.context("not an A/B phone")?;
    let donor = Path::new(skyward_block::BY_NAME).join(format!("boot{}", slot.suffix()));
    if !donor.exists() {
        return Err(anyhow!("the phone has no {} to rebuild", donor.display()).into());
    }
    // Each step is said as it is reached: the rebuild runs on a thread of
    // its own and its failure only reaches the screen, which cannot be read
    // from a computer, so what it got through is the kernel log's to keep.
    let _ = skyward_sys::kmsg(&format!("rebuilding {} around {FINAL_RAMDISK_GZ} into {SELF_IMG}", donor.display()));
    if let Some(parent) = Path::new(SELF_IMG).parent() {
        fs::create_dir_all(parent).with_context(|| format!("make {}", parent.display()))?;
    }
    // The boot partition as it stands is kept before anything is rebuilt from
    // it: it is the only copy of what the phone starts from now, and a
    // rebuild that goes wrong — a kernel that turns out not to read the
    // ramdisk written beside it, a write that is cut short — leaves the phone
    // with no way to start that a computer could not put back. The copy is
    // the image a flash from a computer would write, whole and at its own
    // size, so that it is enough on its own.
    if let Err(e) = keep_donor(&donor) {
        // A copy that cannot be made is said and gone on with: the rebuild
        // itself is no less sound for it, and refusing it would leave the
        // user with no way to make the recovery permanent at all.
        let _ = skyward_sys::kmsg(&format!("{} is not kept: {e:#}", donor.display()));
    }
    // The carried ramdisk is the boot image's ramdisk already, gzipped as
    // the kernel reads it; it is what a flash of the boot partition leaves.
    // Pack leaves the installers out of it, so the ramdisk the running
    // recovery holds and the one a permanent install leaves behind share
    // one copy of each: they are put in from this running recovery's own
    // files, and the archive is made anew, gzipped as the kernel reads it.
    let carried = carried_ramdisk(&donor)?;
    let first = image_for(&donor, &carried, SELF_IMG)?;
    // The other slot's own kernel decides whether one image can go to both:
    // the two slots need not hold the same kernel — an update or a patch can
    // have left them a build apart — and a kernel written into the slot it
    // was not built for is one the phone's own modules refuse with ENOEXEC,
    // which leaves that slot with no recovery and no way to start. Where the
    // other slot holds the very same kernel, the image built here is as much
    // its own as the slot it was built from, and the page writes both.
    let other = slot.other();
    let other_donor = Path::new(skyward_block::BY_NAME).join(format!("boot{}", other.suffix()));
    let same_kernel = if other_donor.exists() {
        match same_kernel(&donor, &other_donor) {
            Ok(same) => same,
            // A slot that cannot be read is one this cannot vouch for, and
            // the slot the phone runs from is written either way.
            Err(e) => {
                let _ = skyward_sys::kmsg(&format!("{} is not compared with {}: {e:#}", other_donor.display(), donor.display()));
                false
            }
        }
    } else {
        false
    };
    let _ = skyward_sys::kmsg(&format!("the boot image rebuilt from this recovery's ramdisk is at {first}"));
    if same_kernel {
        let _ = skyward_sys::kmsg(&format!("{} holds the same kernel, so the image goes to both slots", other_donor.display()));
    } else {
        let _ = skyward_sys::kmsg(&format!("{} holds another kernel, so the image goes to the slot the phone runs from alone", other_donor.display()));
    }
    Ok(same_kernel)
}

/// Whether the two boot partitions hold the same kernel, by the digest of
/// what each holds in the place a boot image's kernel lies.
fn same_kernel(one: &Path, another: &Path) -> Result<bool> {
    let digest = |from: &Path| -> Result<[u8; 32]> {
        let mut head = fs::File::open(from).with_context(|| format!("read {}", from.display()))?;
        let (_, kernel) = skyward_bootimg::donor_head(&mut head).with_context(|| format!("read the kernel in {}", from.display()))?;
        Ok(sha256(&kernel))
    };
    Ok(digest(one)? == digest(another)?)
}

/// Where the boot partition is kept before it is rebuilt from, beside the
/// image the rebuild writes: the two are read together, and the one to flash
/// back is the one that was there.
const DONOR_KEPT: &str = "/skyward/run/donor.img";

/// Keep the boot partition `donor` as it stands, whole, so that a rebuild
/// that goes wrong can be put back from a computer. Written to a file of its
/// own beside the rebuilt image, then read back and compared by digest: a
/// copy that is short of what it should be is no copy to leave behind.
fn keep_donor(donor: &Path) -> Result<()> {
    let size = skyward_block::size_bytes(donor).with_context(|| format!("find the size of {}", donor.display()))?;
    let mut from = fs::File::open(donor).with_context(|| format!("read {}", donor.display()))?;
    let mut to = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(DONOR_KEPT)
        .with_context(|| format!("write {DONOR_KEPT}"))?;
    let mut hasher = Sha256::new();
    let mut held = vec![0u8; 1 << 20];
    let mut done = 0u64;
    while done < size {
        let want = ((size - done) as usize).min(held.len());
        let got = from.read(&mut held[..want]).with_context(|| format!("read {} at {done}", donor.display()))?;
        ensure!(got > 0, "{} ended {got} bytes short of {size}", donor.display());
        to.write_all(&held[..got]).with_context(|| format!("write {DONOR_KEPT} at {done}"))?;
        hasher.update(&held[..got]);
        done += got as u64;
    }
    to.sync_all().with_context(|| format!("{DONOR_KEPT} does not reach the disk"))?;
    let written: [u8; 32] = hasher.finalize().into();
    // Read back what was written, as the image written to a partition is
    // read back: a copy that differs from what was read is one that cannot
    // be flashed back with any confidence.
    let mut back = OpenOptions::new().read(true).open(DONOR_KEPT).with_context(|| format!("read {DONOR_KEPT} back"))?;
    let mut read_back = Sha256::new();
    let mut at = 0u64;
    loop {
        let got = back.read(&mut held).with_context(|| format!("read {DONOR_KEPT} back at {at}"))?;
        if got == 0 {
            break;
        }
        read_back.update(&held[..got]);
        at += got as u64;
    }
    let read: [u8; 32] = read_back.finalize().into();
    ensure!(at == size, "{DONOR_KEPT} is {at} bytes where {size} were written");
    ensure!(read == written, "{DONOR_KEPT} is not what {} holds", donor.display());
    let _ = skyward_sys::kmsg(&format!("{DONOR_KEPT} keeps the {size} bytes of {}", donor.display()));
    Ok(())
}

/// The digest of `bytes`, as the kernel's own tooling takes it.
fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

/// The ramdisk a permanent install leaves in the boot partition: the one the
/// phone's boot partition holds now, with this recovery's own files put into
/// it and nothing else of it taken away.
///
/// The donor's ramdisk is the base, not this recovery's own: a kernel
/// patcher's work lives in the ramdisk's early files as much as in the
/// kernel — the `init` that runs before the recovery does, the contexts it
/// is read under, the rules that set the port up — and a rebuild that put
/// another ramdisk in its place leaves the phone starting from a kernel
/// whose patch expects files that are not there. A third-party recovery's
/// own files stay where they are too: the phone came up on them before this
/// rebuild, and what else they carry is not this recovery's to take away.
///
/// What goes in is what this recovery needs to be itself: its binary, the
/// commands an install script looks for that are links to it, its config and
/// fonts, and the installers and patch tools it carries.
fn carried_ramdisk(donor: &Path) -> Result<Vec<u8>> {
    let mut carried = {
        let mut file = fs::File::open(donor).with_context(|| format!("read {}", donor.display()))?;
        skyward_bootimg::donor_ramdisk(&mut file).with_context(|| format!("unpack the ramdisk {}", donor.display()))?
    };
    let before = carried.entries.len();
    let _ = skyward_sys::kmsg(&format!("{} holds a ramdisk of {before} entries", donor.display()));
    // The files this recovery runs from are checked against what its own
    // ramdisk carries for them before anything is written: a file that has
    // gone from the running recovery — an install script that removed what
    // it needed, a program that was replaced — would leave a recovery
    // missing a part of itself. Each is checked by its digest, which is what
    // a file of the same name and length cannot be told apart by.
    let own = Ramdisk::decode(&fs::read(FINAL_RAMDISK_GZ).with_context(|| format!("read {FINAL_RAMDISK_GZ}"))?)
        .with_context(|| format!("unpack {FINAL_RAMDISK_GZ}"))?;
    let mut checked = 0;
    for path in skyward_config::ramdisk::MAGISK.iter().chain(skyward_config::ramdisk::KPATCH.iter()).chain(skyward_config::ramdisk::KPATCH_TOOLS.iter()) {
        let Some(entry) = own.entries.iter().find(|e| e.name == *path) else {
            // This recovery's own ramdisk is built without the installers and
            // the patch tools, so these are put in from its files as they
            // stand and need no checking against it.
            continue;
        };
        let data = fs::read(Path::new("/").join(path)).with_context(|| format!("read /{path}"))?;
        ensure!(
            sha256(&data) == sha256(&entry.data),
            "/{path} is not what {FINAL_RAMDISK_GZ} carries for it, so the rebuild would write a recovery missing it"
        );
        checked += 1;
    }
    let _ = skyward_sys::kmsg(&format!("{checked} files of {FINAL_RAMDISK_GZ} are what this recovery runs from"));
    // This recovery's own files go in over whatever the donor holds at the
    // same name: its binary where the donor's own recovery binary is, and
    // the links an install script looks for, which in a donor that is
    // another recovery's are that recovery's own programs. A name the donor
    // holds as something other than a regular file is dropped whole, for
    // `replace` keeps the mode of what it writes over and has none to keep
    // for a folder or a link.
    let put = |carried: &mut Ramdisk, path: &str, mode: u32, data: Vec<u8>| -> Result<()> {
        match carried.find(path) {
            Some(e) if e.is_file() => carried.replace(path, data).with_context(|| format!("replace /{path}")),
            Some(_) => {
                carried.remove_tree(path).with_context(|| format!("drop /{path}"))?;
                carried.add(path, mode, data).with_context(|| format!("add /{path}"))
            }
            None => carried.add(path, mode, data).with_context(|| format!("add /{path}")),
        }
    };
    for entry in own.entries.iter().filter(|e| !e.is_dir() && e.name.starts_with("skyward/")) {
        put(&mut carried, &entry.name, entry.mode, entry.data.clone())?;
    }
    let (_, recovery) = skyward_config::ramdisk::RECOVERY.rsplit_once('/').expect("the recovery binary is in a folder");
    let binary = own.find(skyward_config::ramdisk::RECOVERY).context("this recovery's own ramdisk holds no recovery binary")?;
    put(&mut carried, skyward_config::ramdisk::RECOVERY, 0o755, binary.data.clone())?;
    for command in skyward_config::ramdisk::COMMANDS {
        // A donor that is another recovery's holds its own program of the
        // same name, as TWRP's does for avbctl: this recovery's binary is
        // what these commands are, so a plain file there gives way to the
        // link.
        if carried.link(command, recovery).is_err() {
            carried.remove_tree(command)?;
            carried.link(command, recovery)?;
        }
    }
    // The installers and the patch tools, which this recovery's own ramdisk
    // is built without and the running recovery holds as files.
    for path in skyward_config::ramdisk::MAGISK.iter().chain(skyward_config::ramdisk::KPATCH.iter()) {
        let data = fs::read(Path::new("/").join(path)).with_context(|| format!("read the installer /{path}"))?;
        put(&mut carried, path, 0o644, data)?;
    }
    for path in skyward_config::ramdisk::KPATCH_TOOLS {
        let data = fs::read(Path::new("/").join(path)).with_context(|| format!("read the patcher /{path}"))?;
        put(&mut carried, path, 0o755, data)?;
    }
    let _ = skyward_sys::kmsg(&format!("this recovery's own files go into a ramdisk of {} entries", carried.entries.len()));
    carried.encode_with(Compression::Gzip).context("pack the ramdisk carried anew")
}

/// The image `donor` makes with this recovery's `ramdisk`, at `to`: the
/// donor's own header and kernel, with the kernel made one that reads the
/// ramdisk where it was built to skip it.
fn image_for(donor: &Path, ramdisk: &[u8], to: &str) -> Result<String, RefitError> {
    if !donor.exists() {
        return Err(anyhow!("the phone has no {} to rebuild", donor.display()).into());
    }
    // The donor's kernel is kept whole, so it has to be one that reads the
    // ramdisk written beside it. A kernel built to skip the ramdisk never
    // unpacks what this rebuild writes: the phone would start with no
    // recovery to reach and no way back from the system but a flash from a
    // computer. Where the kernel holds the one switch name that skips it,
    // that name is written as the one that reads it — the four bytes of the
    // name alone, which leaves the rest of the kernel as the build wrote it.
    // The donor is read for its head alone first, which is all this needs to
    // tell, so a kernel that cannot be used is refused before the 192 MiB
    // partition is read through and the ramdisk laid out again.
    let kernel = {
        let mut head = fs::File::open(donor).with_context(|| format!("read {}", donor.display()))?;
        let (_, mut kernel) = skyward_bootimg::donor_head(&mut head).context("read the kernel the phone's boot partition holds")?;
        match reads_ramdisk(&mut kernel) {
            Ok(Reads::Already) => {}
            Ok(Reads::Rewritten(at)) => {
                let _ = skyward_sys::kmsg(&format!(
                    "{} holds a kernel built to skip the ramdisk: its switch name at {at} is written as the one that reads it",
                    donor.display()
                ));
            }
            Err(which) => {
                let _ = skyward_sys::kmsg(&format!("{} holds a kernel that would not read the ramdisk: {which:?}", donor.display()));
                return Err(RefitError::Donor(which));
            }
        }
        kernel
    };
    let ramdisk_len = ramdisk.len() as u64;
    let mut ramdisk = std::io::Cursor::new(ramdisk);
    let mut donor_file = fs::File::open(donor).with_context(|| format!("read {}", donor.display()))?;
    let size = usize::try_from(skyward_block::size_bytes(donor)?).context("find the size of the boot partition")?;
    // Opened to read as well as write: the digest that goes into the vbmeta
    // image is taken by reading the image back out of the file just written,
    // and a file opened only to write cannot be read, which the read fails
    // on with EBADF. The seek past the image's end leaves the middle a hole,
    // so the file stays as small as what is in it.
    let mut out = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(to)
        .with_context(|| format!("write {to}"))?;
    let _ = skyward_sys::kmsg(&format!("the ramdisk of {ramdisk_len} bytes goes into an image of {size} bytes at {to}"));
    skyward_bootimg::refit_into_with_kernel(&mut out, &mut donor_file, &kernel, &mut ramdisk, ramdisk_len, "boot", size)
        .context("rebuild the boot image around this recovery's ramdisk")?;
    out.sync_all().context("the boot image rebuilt does not reach the disk")?;
    Ok(to.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A kernel whose string table holds `names` one after another, among
    /// other strings as a kernel's table does.
    fn kernel(names: &[&[u8]]) -> Vec<u8> {
        let mut out = b"some other strings\0".to_vec();
        for name in names {
            out.extend_from_slice(b"before=\0");
            out.extend_from_slice(name);
            out.extend_from_slice(b"\0after=\0");
        }
        out
    }

    #[test]
    fn a_kernel_that_already_reads_a_ramdisk_is_kept_as_it_is() {
        let mut k = kernel(&[WANT]);
        let before = k.clone();
        assert_eq!(reads_ramdisk(&mut k), Ok(Reads::Already));
        assert_eq!(k, before, "nothing is written where nothing needs to be");
        assert_eq!(Donor::of(&before), None);
    }

    #[test]
    fn a_kernel_built_to_skip_the_ramdisk_is_made_to_read_it() {
        let mut k = kernel(&[SKIP]);
        let len = k.len();
        let at = k.windows(SKIP.len()).position(|w| w == SKIP).unwrap();
        assert_eq!(reads_ramdisk(&mut k), Ok(Reads::Rewritten(at)));
        assert_eq!(k.len(), len, "the kernel's length does not change");
        assert!(k.windows(WANT.len()).any(|w| w == WANT), "the name that reads it is in");
        assert!(!k.windows(SKIP.len()).any(|w| w == SKIP), "the name that skips it is gone");
        assert_eq!(Donor::of(&k), None, "the kernel made over is one that reads a ramdisk");
    }

    #[test]
    fn only_the_four_bytes_of_the_name_are_written() {
        let mut k = kernel(&[SKIP]);
        let before = k.clone();
        let at = k.windows(SKIP.len()).position(|w| w == SKIP).unwrap();
        reads_ramdisk(&mut k).unwrap();
        let changed: Vec<usize> = (0..k.len()).filter(|&i| k[i] != before[i]).collect();
        assert_eq!(changed, (at..at + 4).collect::<Vec<_>>(), "four bytes, at the name's first four");
        assert_eq!(&k[at..at + 4], b"want");
        assert_eq!(&k[at + 4..at + SKIP.len()], b"_initramfs", "the rest of the name stays as the build wrote it");
    }

    #[test]
    fn a_kernel_without_either_name_is_refused() {
        let mut k = kernel(&[]);
        let before = k.clone();
        assert_eq!(reads_ramdisk(&mut k), Err(Donor::NeverReadsRamdisk));
        assert_eq!(k, before, "nothing is written to a kernel that cannot be made over");
        assert_eq!(Donor::of(&before), Some(Donor::NeverReadsRamdisk));
    }

    #[test]
    fn a_kernel_holding_the_name_to_skip_twice_is_refused() {
        let mut k = kernel(&[SKIP, SKIP]);
        let before = k.clone();
        assert_eq!(reads_ramdisk(&mut k), Err(Donor::SkipsRamdisk));
        assert_eq!(k, before, "nothing is written where the switch cannot be told");
        assert_eq!(Donor::of(&before), Some(Donor::SkipsRamdisk));
    }

    #[test]
    fn a_kernel_holding_both_names_is_one_that_already_reads_a_ramdisk() {
        let mut k = kernel(&[SKIP, WANT]);
        let before = k.clone();
        assert_eq!(reads_ramdisk(&mut k), Ok(Reads::Already));
        assert_eq!(k, before, "a kernel that reads a ramdisk already is kept whole");
    }

    #[test]
    fn a_name_spelled_as_the_kernel_spells_it_is_found() {
        // The string table holds the spelling the build used, which is not
        // always the lower case this code writes.
        let mut k = kernel(&[b"SKIP_INITRAMFS"]);
        assert_eq!(Donor::of(&k), Some(Donor::SkipsRamdisk), "the name is found whatever its case");
        reads_ramdisk(&mut k).unwrap();
        assert!(k.windows(WANT.len()).any(|w| w.eq_ignore_ascii_case(WANT)), "and written in the kernel's own case");
        assert_eq!(&k[k.len() - b"\0after=\0".len() - SKIP.len()..][..4], b"want", "the four bytes are the lower case this writes");
    }
}
