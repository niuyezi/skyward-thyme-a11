use anyhow::{bail, ensure, Context, Result};
use cpio::{NewcBuilder, NewcReader};
use std::ffi::{CString, OsStr};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};

/// One cpio entry with the metadata the kernel restores when it unpacks the
/// archive into rootfs.
#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub mtime: u32,
    pub nlink: u32,
    pub dev: (u32, u32),
    pub rdev: (u32, u32),
    pub data: Vec<u8>,
}

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFLNK: u32 = 0o120000;
const S_IFCHR: u32 = 0o020000;
const S_IFBLK: u32 = 0o060000;
const S_IFIFO: u32 = 0o010000;
const S_IFSOCK: u32 = 0o140000;

/// The permissions a stock ramdisk gives its links, such as the commands
/// in system/bin that stand for toybox.
const LINK_MODE: u32 = 0o755;

/// How a boot image's ramdisk is compressed. The kernel's initramfs unpacker
/// takes what its own build enabled: a GKI phone takes LZ4, and a phone whose
/// kernel predates it, as Android 11's 4.19 kernels do, takes gzip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    /// LZ4 in legacy framing, as AOSP packs boot ramdisks.
    Lz4,
    /// gzip, as Android 11 and earlier pack boot ramdisks.
    Gzip,
}

impl Compression {
    /// The compression `compressed` is in, told by its first bytes. Nothing
    /// that says otherwise is taken for gzip, which is what a phone whose
    /// kernel predates LZ4 carries.
    pub fn of(compressed: &[u8]) -> Compression {
        // LZ4 legacy framing starts 0x04 0x22 0x4d 0x18.
        if compressed.starts_with(&[0x04, 0x22, 0x4d, 0x18]) {
            Compression::Lz4
        } else {
            Compression::Gzip
        }
    }
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR
    }

    /// A regular file, which is what [`Ramdisk::replace`] writes over: the
    /// mode of what it replaces is kept, and a folder or a link has none to
    /// keep.
    pub fn is_file(&self) -> bool {
        self.mode & S_IFMT == S_IFREG
    }
}

/// An initramfs held in memory, so entries keep their owners, modes and
/// device numbers exactly as the archive had them.
pub struct Ramdisk {
    pub entries: Vec<Entry>,
}

impl Ramdisk {
    /// Unpack a compressed newc archive, as Android boot images carry: LZ4 in
    /// legacy framing, or gzip on a phone whose kernel predates LZ4.
    pub fn decode(compressed: &[u8]) -> Result<Self> {
        let mut cpio = Vec::new();
        match Compression::of(compressed) {
            Compression::Lz4 => lz4_flex::frame::FrameDecoder::new(compressed)
                .read_to_end(&mut cpio)
                .context("lz4 decode")?,
            Compression::Gzip => flate2::read::GzDecoder::new(compressed)
                .read_to_end(&mut cpio)
                .context("gzip decode")?,
        };
        let mut entries = Vec::new();
        let mut rest = Cursor::new(cpio.as_slice());
        loop {
            let mut r = NewcReader::new(rest).context("cpio entry")?;
            if r.entry().is_trailer() {
                break;
            }
            let e = r.entry();
            let mut entry = Entry {
                name: e.name().to_string(),
                mode: e.mode(),
                uid: e.uid(),
                gid: e.gid(),
                mtime: e.mtime(),
                nlink: e.nlink(),
                dev: (e.dev_major(), e.dev_minor()),
                rdev: (e.rdev_major(), e.rdev_minor()),
                data: Vec::with_capacity(e.file_size() as usize),
            };
            r.read_to_end(&mut entry.data).with_context(|| format!("cpio data of {}", entry.name))?;
            entries.push(entry);
            rest = r.finish().context("cpio entry end")?;
        }
        Ok(Ramdisk { entries })
    }

    /// Pack as a newc archive compressed the way AOSP packs boot ramdisks,
    /// with the reference `lz4` tool in legacy framing (the kernel's initramfs
    /// unpacker reads no other LZ4 framing) at its highest compression.
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.encode_with(Compression::Lz4)
    }

    /// Pack as a newc archive compressed `compression`: LZ4 in legacy framing
    /// through the reference `lz4` tool, or gzip for a kernel that reads only
    /// that. The phone's own ramdisk is written back the way it came.
    pub fn encode_with(&self, compression: Compression) -> Result<Vec<u8>> {
        let cpio = self.archive()?;
        match compression {
            Compression::Lz4 => lz4_tool(&cpio),
            Compression::Gzip => {
                let mut out = Vec::new();
                let mut e = flate2::write::GzEncoder::new(&mut out, flate2::Compression::best());
                e.write_all(&cpio).context("gzip encode")?;
                e.finish().context("gzip encode")?;
                Ok(out)
            }
        }
    }

    /// Pack as a newc archive, uncompressed.
    pub fn archive(&self) -> Result<Vec<u8>> {
        let mut cpio = Vec::new();
        for (ino, e) in self.entries.iter().enumerate() {
            let size = u32::try_from(e.data.len()).with_context(|| format!("{} is too large", e.name))?;
            let mut w = NewcBuilder::new(&e.name)
                .ino(300_000 + ino as u32)
                .mode(e.mode)
                .uid(e.uid)
                .gid(e.gid)
                .mtime(e.mtime)
                .nlink(e.nlink)
                .dev_major(e.dev.0)
                .dev_minor(e.dev.1)
                .rdev_major(e.rdev.0)
                .rdev_minor(e.rdev.1)
                .write(&mut cpio, size);
            w.write_all(&e.data)?;
            w.finish()?;
        }
        cpio::newc::trailer(&mut cpio)?;
        Ok(cpio)
    }

    pub fn find(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    /// Unpack the archive over `root`, as the kernel unpacks each archive of
    /// an initramfs over those before it: an entry takes the place of what
    /// is there of another kind, a folder already there stays, and each
    /// entry gets the archive's owner, mode and time, a folder's time once
    /// everything in it is in. Where a file is already there, the entry is
    /// made anew, where the kernel writes over it, so that a program
    /// running from that file is left alone.
    pub fn unpack(&self, root: &Path) -> Result<()> {
        for e in &self.entries {
            let path = root.join(&e.name);
            unpack(e, &path).with_context(|| format!("unpack {}", path.display()))?;
        }
        for e in self.entries.iter().filter(|e| e.is_dir()) {
            let path = root.join(&e.name);
            set_time(&path, e.mtime).with_context(|| format!("unpack {}", path.display()))?;
        }
        Ok(())
    }

    /// Replace a regular file's contents, keeping its owner and mode.
    pub fn replace(&mut self, name: &str, data: Vec<u8>) -> Result<()> {
        match self.entries.iter_mut().find(|e| e.name == name) {
            Some(e) if e.mode & S_IFMT == S_IFREG => {
                e.data = data;
                Ok(())
            }
            Some(_) => bail!("{name} is not a regular file"),
            None => bail!("{name} is not in the ramdisk"),
        }
    }

    /// Drop `name` and everything under it, as the kernel would find
    /// nothing there: a folder's entries go with the folder.
    pub fn remove_tree(&mut self, name: &str) -> Result<()> {
        let before = self.entries.len();
        let prefix = format!("{}/", name.trim_end_matches('/'));
        self.entries.retain(|e| e.name != name && !e.name.starts_with(&prefix));
        ensure!(self.entries.len() != before, "{name} is not in the ramdisk");
        Ok(())
    }

    /// Add a root-owned regular file, creating missing parent directories.
    pub fn add(&mut self, name: &str, mode: u32, data: Vec<u8>) -> Result<()> {
        self.insert(name, S_IFREG | mode, data)
    }

    /// Point `name` to `target`: a link already there is pointed anew, and
    /// otherwise a root-owned link is added, creating missing parent
    /// directories.
    pub fn link(&mut self, name: &str, target: &str) -> Result<()> {
        match self.entries.iter_mut().find(|e| e.name == name) {
            Some(e) if e.mode & S_IFMT == S_IFLNK => {
                e.data = target.as_bytes().to_vec();
                Ok(())
            }
            Some(_) => bail!("{name} is in the ramdisk and is not a link"),
            None => self.insert(name, S_IFLNK | LINK_MODE, target.as_bytes().to_vec()),
        }
    }

    fn insert(&mut self, name: &str, mode: u32, data: Vec<u8>) -> Result<()> {
        if self.find(name).is_some() {
            bail!("{name} is already in the ramdisk");
        }
        let parts: Vec<&str> = name.split('/').collect();
        let mut parent = String::new();
        for part in &parts[..parts.len() - 1] {
            if !parent.is_empty() {
                parent.push('/');
            }
            parent.push_str(part);
            match self.find(&parent) {
                Some(e) if e.is_dir() => {}
                Some(_) => bail!("{parent} is not a directory"),
                None => self.entries.push(root_entry(&parent, S_IFDIR | 0o755, Vec::new())),
            }
        }
        self.entries.push(root_entry(name, mode, data));
        Ok(())
    }

    /// The ramdisk this recovery is running from, read back off the root it
    /// was unpacked into: every entry of that root, with the mounts made
    /// over it left out — their folders go in empty, as a mount needs
    /// somewhere to land — and this recovery's own scratch under
    /// `/skyward/run` with them.
    ///
    /// A permanent install carries this ramdisk instead of putting this
    /// recovery's files into the boot partition's. That one may hold another
    /// recovery whole: a third-party ROM's boot image carries its own
    /// `init`, its own recovery rules and its own policy, and this recovery's
    /// files put into that one made an image of two recoveries — the phone
    /// started its system and had no recovery to reach. The ramdisk this
    /// recovery runs from is the one known to work with the kernel the phone
    /// keeps, so that is what goes back.
    pub fn of_running() -> Result<Self> {
        let mut over: Vec<String> = MOUNTS.iter().map(|name| (*name).to_string()).collect();
        // Whatever else is mounted now is another filesystem as well.
        over.extend(mount_points());
        // The recovery's scratch is a folder of the ramdisk, but what is in
        // it — logs, the image staged for writing, screenshots — is this
        // start's own and no part of what a later start should find.
        over.push("skyward/run".to_string());
        let ramdisk = Self::of_tree(Path::new("/"), &over)?;
        // A tree far larger than a boot partition is not a ramdisk but a
        // filesystem mounted where these mounts did not say; nothing that
        // large is written into a boot partition to be refused there.
        let held: u64 = ramdisk.entries.iter().map(|e| e.data.len() as u64).sum();
        ensure!(held <= RAMDISK_MOST, "the root this recovery runs on holds {held} bytes, more than a ramdisk can be");
        // The two files a start comes through: the shim the kernel runs, and
        // the stock init it hands over to.
        ensure!(ramdisk.find("init").is_some_and(|e| e.is_file()), "the root this runs on holds no init");
        ensure!(ramdisk.find("system/bin/init").is_some_and(|e| e.is_file()), "the root this runs on holds no system/bin/init");
        Ok(ramdisk)
    }

    /// Pack the tree at `root` as an initramfs, `over` naming the folders
    /// whose contents are another filesystem's: each goes in as the empty
    /// folder it stands as.
    pub fn of_tree(root: &Path, over: &[String]) -> Result<Self> {
        let mut entries = Vec::new();
        walk(root, "", over, &mut entries).with_context(|| format!("read the tree at {}", root.display()))?;
        Ok(Ramdisk { entries })
    }
}

/// The folders of a running recovery that hold no ramdisk of their own:
/// each is a mount point, and what is under it is another filesystem's.
const MOUNTS: &[&str] = &[
    "acct",
    "cache",
    "config",
    "data",
    "data_mirror",
    "debug_ramdisk",
    "dev",
    "metadata",
    "mnt",
    "proc",
    "sdcard",
    "second_stage_resources",
    "sideload",
    "storage",
    "sys",
    "tmp",
];

/// The most a ramdisk held in memory comes to on this phone: the boot
/// partition is 192 MiB and the kernel beside it half of that, so a tree
/// past this is a mounted filesystem read by mistake.
const RAMDISK_MOST: u64 = 256 << 20;

/// The mount points over the root, other than the root itself, as
/// `/proc/mounts` names them with the escapes undone and the leading slash
/// taken off, to match the names of an archive.
fn mount_points() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(text) = fs::read_to_string("/proc/mounts") {
        for line in text.lines() {
            let Some(at) = line.split_whitespace().nth(1) else { continue };
            let name = unescape(at);
            let name = name.trim_start_matches('/').trim_end_matches('/');
            if !name.is_empty() {
                out.push(name.to_string());
            }
        }
    }
    out
}

/// `text` with the octal escapes `/proc/mounts` writes a space, a tab, a
/// newline or a backslash as undone.
fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let digits = std::str::from_utf8(&bytes[i + 1..i + 4]).ok().and_then(|d| u8::from_str_radix(d, 8).ok());
            if let Some(byte) = digits {
                out.push(byte);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One folder of the tree being packed: its entries go into `entries` with a
/// folder before what is in it, and a folder `over` names goes in empty.
fn walk(dir: &Path, name: &str, over: &[String], entries: &mut Vec<Entry>) -> Result<()> {
    let mut items: Vec<fs::DirEntry> = fs::read_dir(dir)
        .with_context(|| format!("read {}", dir.display()))?
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("read {}", dir.display()))?;
    items.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    for item in items {
        let file = item.file_name();
        let Some(file) = file.to_str() else { continue };
        let rel = if name.is_empty() { file.to_string() } else { format!("{name}/{file}") };
        let path = item.path();
        let meta = fs::symlink_metadata(&path).with_context(|| format!("look at {}", path.display()))?;
        if meta.is_dir() {
            entries.push(entry_of(&rel, &meta, Vec::new()));
            if !over.iter().any(|point| *point == rel) {
                walk(&path, &rel, over, entries)?;
            }
        } else if meta.file_type().is_symlink() {
            let target = fs::read_link(&path).with_context(|| format!("read the link {}", path.display()))?;
            entries.push(entry_of(&rel, &meta, target.as_os_str().as_bytes().to_vec()));
        } else if meta.is_file() {
            let data = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
            entries.push(entry_of(&rel, &meta, data));
        }
        // A socket or a pipe is made by a program that runs, and a device
        // node by ueventd from its own table: neither is carried.
    }
    Ok(())
}

/// The entry `name` makes with the owner, mode and time `meta` names, and
/// `data` — a file's contents or a link's target.
fn entry_of(name: &str, meta: &fs::Metadata, data: Vec<u8>) -> Entry {
    let mode = meta.mode();
    let kind = mode & S_IFMT;
    Entry {
        name: name.to_string(),
        mode,
        uid: meta.uid(),
        gid: meta.gid(),
        mtime: u32::try_from(meta.mtime()).unwrap_or(0),
        nlink: if kind == S_IFDIR { 2 } else { 1 },
        dev: (0, 0),
        rdev: if kind == S_IFCHR || kind == S_IFBLK { (major(meta.rdev()), minor(meta.rdev())) } else { (0, 0) },
        data,
    }
}

/// The major number of a device, as the kernel's `new_encode_dev` packs it.
fn major(dev: u64) -> u32 {
    (((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff)) as u32
}

/// Its minor number.
fn minor(dev: u64) -> u32 {
    ((dev & 0xff) | ((dev >> 12) & !0xff)) as u32
}

fn root_entry(name: &str, mode: u32, data: Vec<u8>) -> Entry {
    let nlink = if mode & S_IFMT == S_IFDIR { 2 } else { 1 };
    Entry { name: name.to_string(), mode, uid: 0, gid: 0, mtime: 0, nlink, dev: (0, 0), rdev: (0, 0), data }
}

fn c_path(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_bytes()).context("a NUL in the path")
}

/// One entry of [`Ramdisk::unpack`] at `path`.
fn unpack(e: &Entry, path: &Path) -> Result<()> {
    let kind = e.mode & S_IFMT;
    let mode = e.mode & 0o7777;
    let kept = match fs::symlink_metadata(path) {
        Ok(there) if there.is_dir() && kind == S_IFDIR => true,
        Ok(there) if there.is_dir() => {
            fs::remove_dir(path).context("take away the folder there")?;
            false
        }
        Ok(_) => {
            fs::remove_file(path).context("take away what is there")?;
            false
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err).context("look at what is there"),
    };
    match kind {
        S_IFDIR if kept => {}
        S_IFDIR => fs::DirBuilder::new().mode(mode).create(path).context("make the folder")?,
        S_IFREG => {
            let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(path).context("make the file")?;
            file.write_all(&e.data).context("write the file")?;
        }
        S_IFLNK => std::os::unix::fs::symlink(OsStr::from_bytes(&e.data), path).context("make the link")?,
        S_IFCHR | S_IFBLK | S_IFIFO | S_IFSOCK => {
            let dev = libc::makedev(e.rdev.0 as _, e.rdev.1 as _);
            if unsafe { libc::mknod(c_path(path)?.as_ptr(), e.mode as libc::mode_t, dev) } != 0 {
                return Err(std::io::Error::last_os_error()).context("make the node");
            }
        }
        _ => bail!("mode {:o} is no kind of file", e.mode),
    }
    std::os::unix::fs::lchown(path, Some(e.uid), Some(e.gid)).context("give it its owner")?;
    // Taking an owner clears the set-ID bits, so the mode comes after; a
    // link has none of its own.
    if kind != S_IFLNK {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).context("give it its mode")?;
    }
    if kind != S_IFDIR {
        set_time(path, e.mtime)?;
    }
    Ok(())
}

/// Give `path` itself, a link or not, `mtime` as the time it was last
/// changed and read.
fn set_time(path: &Path, mtime: u32) -> Result<()> {
    let at = libc::timespec { tv_sec: mtime as libc::time_t, tv_nsec: 0 };
    let times = [at, at];
    if unsafe { libc::utimensat(libc::AT_FDCWD, c_path(path)?.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(std::io::Error::last_os_error()).context("give it its time");
    }
    Ok(())
}

/// The legacy LZ4 framing's magic number.
const LZ4_LEGACY_MAGIC: u32 = 0x184C_2102;
/// The most a block of the legacy framing unpacks to; the kernel unpacks no
/// more of one.
const LZ4_LEGACY_BLOCK: usize = 8 << 20;

/// `input` compressed in LZ4's legacy framing, the one the kernel's initramfs
/// unpacker reads: the magic number, then each 8 MiB of `input` as one LZ4
/// block with its compressed length before it. The kernel reads the ramdisks
/// the bootloader joins as one such stream, going on from one into the next
/// only where that one starts with the magic number. Compressed in process,
/// with no `lz4` tool, as the recovery does on the phone.
pub fn lz4_legacy(input: &[u8]) -> Vec<u8> {
    let mut out = LZ4_LEGACY_MAGIC.to_le_bytes().to_vec();
    for chunk in input.chunks(LZ4_LEGACY_BLOCK) {
        let block = lz4_flex::block::compress(chunk);
        let len = u32::try_from(block.len()).expect("8 MiB compresses to less than 4 GiB");
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&block);
    }
    out
}

fn lz4_tool(input: &[u8]) -> Result<Vec<u8>> {
    let mut child = Command::new("lz4")
        .args(["-l", "-12", "--favor-decSpeed", "-c"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("run lz4 (install it, e.g. `brew install lz4`)")?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output().context("lz4")?;
    writer.join().expect("lz4 writer thread").context("feed lz4")?;
    if !out.status.success() {
        bail!("lz4 exited with {}", out.status);
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_keeps_metadata() {
        let mut rd = Ramdisk { entries: Vec::new() };
        rd.add("system/bin/recovery", 0o750, b"binary".to_vec()).unwrap();
        rd.entries.push(Entry {
            name: "dev/console".into(),
            mode: 0o020600,
            uid: 0,
            gid: 0,
            mtime: 0,
            nlink: 1,
            dev: (0, 0),
            rdev: (5, 1),
            data: Vec::new(),
        });
        let back = Ramdisk::decode(&rd.encode().unwrap()).unwrap();
        let names: Vec<&str> = back.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["system", "system/bin", "system/bin/recovery", "dev/console"]);
        let bin = back.find("system/bin/recovery").unwrap();
        assert_eq!((bin.mode, bin.data.as_slice()), (S_IFREG | 0o750, b"binary".as_slice()));
        assert_eq!(back.find("dev/console").unwrap().rdev, (5, 1));
        assert!(rd.add("system/bin/recovery", 0o644, Vec::new()).is_err());
    }

    /// What the reference `lz4` tool unpacks `packed` to.
    fn unpacked_by_the_tool(packed: &[u8]) -> Vec<u8> {
        let mut child = Command::new("lz4").args(["-d", "-c"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = packed.to_vec();
        let writer = std::thread::spawn(move || stdin.write_all(&input));
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap().unwrap();
        assert!(out.status.success(), "lz4 -d exited with {}", out.status);
        out.stdout
    }

    #[test]
    fn a_legacy_stream_starts_with_its_magic_and_unpacks_whole() {
        // Past one block of 8 MiB, compressible in places.
        let input: Vec<u8> = (0..20u32 << 20).map(|i| if i % 3 == 0 { (i / 7) as u8 } else { 0x5a }).collect();
        let packed = lz4_legacy(&input);
        assert_eq!(packed[..4], [0x02, 0x21, 0x4c, 0x18]);
        assert!(packed.len() < input.len());
        assert_eq!(unpacked_by_the_tool(&packed), input, "the reference tool reads it");
        let mut back = Vec::new();
        lz4_flex::frame::FrameDecoder::new(packed.as_slice()).read_to_end(&mut back).unwrap();
        assert_eq!(back, input);
    }

    #[test]
    fn a_stream_after_the_vendor_ramdisk_is_read_on_into() {
        let mut vendor = Ramdisk { entries: Vec::new() };
        vendor.add("lib/modules/ufs_qcom.ko", 0o644, b"module".to_vec()).unwrap();
        let mut ours = Ramdisk { entries: Vec::new() };
        ours.add("init", 0o750, b"program".to_vec()).unwrap();
        let joined = [vendor.encode().unwrap(), lz4_legacy(&ours.archive().unwrap())].concat();
        assert_eq!(unpacked_by_the_tool(&joined), [vendor.archive().unwrap(), ours.archive().unwrap()].concat(), "both archives, one after the other");
    }

    #[test]
    fn a_link_is_kept_as_a_link_to_its_target() {
        let mut rd = Ramdisk { entries: Vec::new() };
        rd.add("system/bin/recovery", 0o750, b"binary".to_vec()).unwrap();
        rd.link("system/bin/zstd", "recovery").unwrap();
        rd.link("sbin/sh", "/system/bin/sh").unwrap();
        let back = Ramdisk::decode(&rd.encode().unwrap()).unwrap();
        let zstd = back.find("system/bin/zstd").unwrap();
        assert_eq!((zstd.mode, zstd.data.as_slice()), (S_IFLNK | LINK_MODE, b"recovery".as_slice()));
        assert_eq!((zstd.uid, zstd.gid, zstd.nlink), (0, 0, 1));
        assert!(back.find("sbin").is_some_and(Entry::is_dir), "a missing folder is made");
        assert!(rd.link("system/bin/recovery", "zstd").is_err(), "a file is no link to point anew");
        assert!(rd.link("system/bin/recovery/7za", "recovery").is_err(), "a file holds no links");
    }

    /// An entry owned by whoever runs the tests, who can give it that owner.
    fn mine(name: &str, mode: u32, data: &[u8]) -> Entry {
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        Entry { name: name.into(), mode, uid, gid, mtime: 1_500_000_000, nlink: 1, dev: (0, 0), rdev: (0, 0), data: data.to_vec() }
    }

    #[test]
    fn unpacking_over_an_archive_unpacked_before_follows_the_kernel() {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // As the archives before it left the root.
        fs::write(root.join("init"), b"old program").unwrap();
        fs::create_dir(root.join("skyward")).unwrap();
        fs::write(root.join("skyward/system.toml"), b"id = \"test\"").unwrap();
        fs::DirBuilder::new().mode(0o700).create(root.join("dev")).unwrap();
        fs::write(root.join("etc"), b"a file").unwrap();
        std::os::unix::fs::symlink("nowhere", root.join("bin")).unwrap();
        let rd = Ramdisk {
            entries: vec![
                mine("init", S_IFLNK | 0o750, b"/system/bin/init"),
                mine("dev", S_IFDIR | 0o755, b""),
                mine("etc", S_IFLNK | 0o644, b"/system/etc"),
                mine("bin", S_IFDIR | 0o751, b""),
                mine("skyward", S_IFDIR | 0o750, b""),
                mine("system", S_IFDIR | 0o755, b""),
                mine("system/bin", S_IFDIR | 0o755, b""),
                mine("system/bin/init", S_IFREG | 0o750, b"new program"),
                mine("system/bin/pipe", S_IFIFO | 0o600, b""),
            ],
        };
        rd.unpack(root).unwrap();
        let meta = |name: &str| fs::symlink_metadata(root.join(name)).unwrap();
        assert_eq!(fs::read_link(root.join("init")).unwrap(), Path::new("/system/bin/init"), "a link in the file's place");
        assert_eq!(fs::read(root.join("skyward/system.toml")).unwrap(), b"id = \"test\"", "what the archive leaves out stays");
        assert_eq!(meta("dev").permissions().mode() & 0o7777, 0o755, "a folder there stays, with the archive's mode");
        assert_eq!(fs::read_link(root.join("etc")).unwrap(), Path::new("/system/etc"), "a link in the file's place");
        assert!(meta("bin").is_dir(), "a folder in the link's place");
        assert_eq!(meta("bin").permissions().mode() & 0o7777, 0o751);
        assert_eq!(fs::read(root.join("system/bin/init")).unwrap(), b"new program");
        assert_eq!(meta("system/bin/init").permissions().mode() & 0o7777, 0o750);
        assert!(meta("system/bin/pipe").file_type().is_fifo());
        for e in &rd.entries {
            let m = meta(&e.name);
            assert_eq!(m.mtime(), 1_500_000_000, "{} has the archive's time", e.name);
            assert_eq!((m.uid(), m.gid()), (e.uid, e.gid), "{} has the archive's owner", e.name);
        }
    }

    #[test]
    fn a_folder_with_files_in_it_keeps_its_place() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("lib")).unwrap();
        fs::write(dir.path().join("lib/modules.load"), b"").unwrap();
        let rd = Ramdisk { entries: vec![mine("lib", S_IFREG | 0o644, b"a file")] };
        assert!(rd.unpack(dir.path()).is_err());
        assert!(dir.path().join("lib/modules.load").exists());
    }

    #[test]
    fn a_link_already_there_is_pointed_anew_keeping_the_rest_of_its_entry() {
        let mut rd = Ramdisk { entries: Vec::new() };
        rd.add("system/bin/ziptool", 0o755, b"binary".to_vec()).unwrap();
        rd.entries.push(Entry {
            name: "system/bin/unzip".into(),
            mode: S_IFLNK | 0o755,
            uid: 0,
            gid: 2000,
            mtime: 0,
            nlink: 1,
            dev: (0, 0),
            rdev: (0, 0),
            data: b"ziptool".to_vec(),
        });
        let count = rd.entries.len();
        rd.link("system/bin/unzip", "recovery").unwrap();
        let back = Ramdisk::decode(&rd.encode().unwrap()).unwrap();
        let unzip = back.find("system/bin/unzip").unwrap();
        assert_eq!((unzip.data.as_slice(), unzip.mode, unzip.gid), (b"recovery".as_slice(), S_IFLNK | 0o755, 2000));
        assert_eq!(back.entries.len(), count, "no second entry of the name");
        assert!(back.find("system/bin/ziptool").is_some(), "what it pointed to stays");
    }

    #[test]
    fn the_running_ramdisk_carries_the_tree_and_leaves_mounts_empty() {
        let root = tempfile::tempdir().unwrap();
        let at = root.path();
        std::fs::create_dir_all(at.join("system/bin")).unwrap();
        std::fs::write(at.join("init"), b"shim").unwrap();
        std::fs::write(at.join("system/bin/init"), b"stock-init").unwrap();
        std::fs::write(at.join("system/bin/recovery"), b"skyward").unwrap();
        std::fs::create_dir_all(at.join("mnt/system")).unwrap();
        std::fs::write(at.join("mnt/system/build.prop"), b"the installed system's").unwrap();
        std::fs::create_dir_all(at.join("skyward/run")).unwrap();
        std::fs::write(at.join("skyward/run/recovery.log"), b"this start's").unwrap();
        std::fs::write(at.join("skyward/device.toml"), b"device").unwrap();
        std::os::unix::fs::symlink("/system/bin/init", at.join("init.link")).unwrap();

        let over = vec!["mnt".to_string(), "skyward/run".to_string()];
        let rd = Ramdisk::of_tree(at, &over).unwrap();

        assert_eq!(rd.find("init").unwrap().data, b"shim");
        assert_eq!(rd.find("system/bin/init").unwrap().data, b"stock-init");
        assert_eq!(rd.find("system/bin/recovery").unwrap().data, b"skyward");
        // A mount over the ramdisk keeps its folder and nothing under it:
        // the installed system is not this ramdisk's to carry.
        assert!(rd.find("mnt").unwrap().is_dir());
        assert!(rd.find("mnt/system").is_none(), "a mounted system is not carried");
        // Nor does the recovery's own scratch go into the image.
        assert!(rd.find("skyward/run").unwrap().is_dir());
        assert!(rd.find("skyward/run/recovery.log").is_none(), "this start's log is not carried");
        assert_eq!(rd.find("skyward/device.toml").unwrap().data, b"device", "the folder's own files are");
        // A link is carried as a link, not as the name it points at.
        let link = rd.find("init.link").unwrap();
        assert_eq!(link.mode & S_IFMT, S_IFLNK);
        assert_eq!(link.data, b"/system/bin/init");
        // A folder comes before what is in it, as the kernel takes them.
        let names: Vec<&str> = rd.entries.iter().map(|e| e.name.as_str()).collect();
        let at_name = |n: &str| names.iter().position(|x| *x == n).unwrap();
        assert!(at_name("system") < at_name("system/bin"), "the folder before its own folder");
        assert!(at_name("system/bin") < at_name("system/bin/init"), "and before the files in it");
    }

    #[test]
    fn running_ramdisk_mount_points_written_with_escapes_are_read_back() {
        assert_eq!(unescape("/mnt/with\\040space"), "/mnt/with space");
        assert_eq!(unescape("/plain"), "/plain");
    }
}
