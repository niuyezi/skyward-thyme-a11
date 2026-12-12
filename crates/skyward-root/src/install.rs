//! Putting a module into the store from the zip it comes in, without
//! running anything the zip brings: what the zip holds is checked
//! whole, unpacked into the staging area beside the store, given the
//! bits, the owner and the label of the system's own files, and then
//! put where the solution takes it at the next start.
//!
//! Ported from venti1112/skyward-hummer commit 3119c43, with the
//! script-running half left behind on purpose: `customize.sh` and
//! `install.sh` are never run here. A module that unpacks itself
//! (`SKIPUNZIP=1`) or only installs by its legacy script puts nothing
//! in place without that script, so it is refused rather than
//! half-installed; an ordinary module is unpacked whole, and the page
//! says its script did not run. A new module goes into
//! `/data/adb/modules`; an update of one already served is staged in
//! `/data/adb/modules_update` with the `update` flag beside the old
//! one, as the solutions merge it at the next start. Either way it
//! takes effect after a reboot, and nothing here touches the running
//! system.

use crate::module::{self, PROP};
use crate::perm;
use crate::{real_dir, Stopped};
use anyhow::{bail, ensure, Context, Result};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use zip::ZipArchive;

/// The script a module brings, which is unpacked with it and never run.
pub const SCRIPT: &str = "customize.sh";
/// The script of old, which alone unpacks a legacy module: refused.
pub const LEGACY: &str = "install.sh";

/// How much a zip may hold before it is no module this recovery puts
/// in: entries, one file, and all of them together. A module larger
/// than this is refused whole rather than filling the data partition.
const ENTRIES_MAX: usize = 20_000;
const FILE_MAX: u64 = 1 << 30;
const TOTAL_MAX: u64 = 2 << 30;
/// How much of `module.prop` or `customize.sh` is read to know what
/// the zip is.
const PROP_MAX: u64 = 256 * 1024;
const SCRIPT_MAX: u64 = 1024 * 1024;

/// What the page following an install is told as it goes: the files
/// unpacked so far, of how many the zip holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Told {
    Unpacked { done: u64, total: u64 },
}

/// A module put into the store, as the page tells it went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Added {
    pub id: String,
    pub name: String,
    pub version: Option<String>,
    /// A module of that id was served before: this one is staged in
    /// `modules_update` and merged over it at the next start.
    pub staged: bool,
}

/// One entry of the zip, checked: where it goes under the module, and
/// whether it is a folder or a link.
struct Entry {
    at: PathBuf,
    kind: Kind,
    size: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dir,
    File,
    Link,
}

/// Unpack the module the zip at `zip` holds into the store under the
/// `/data/adb` at `adb`. No script in the zip is run. A module that
/// did not go in whole leaves nothing behind, and the module it was to
/// update is served as it was.
pub fn add(adb: &Path, zip: &Path, cancel: &AtomicBool, tell: &mut dyn FnMut(Told)) -> Result<Added> {
    let file = File::open(zip).with_context(|| format!("open {}", zip.display()))?;
    let mut archive = ZipArchive::new(file).with_context(|| format!("read {}", zip.display()))?;
    let described = describe(&mut archive, zip)?;
    refuse_script_only(&mut archive, zip, &described.id)?;
    let entries = checked(&mut archive, zip)?;
    let total = entries.iter().filter(|e| e.kind != Kind::Dir).count() as u64;

    let modules = adb.join("modules");
    let staging_root = adb.join("modules_update");
    make_store_dir(&modules)?;
    make_store_dir(&staging_root)?;
    let staging = staging_root.join(&described.id);
    clear(&staging)?;
    fs::create_dir(&staging).with_context(|| format!("make {}", staging.display()))?;
    perm::set_label(&staging, perm::SYSTEM)?;

    let unpacked = unpack(&mut archive, &entries, &staging, cancel, tell, total).and_then(|()| perms(&staging));
    if let Err(e) = unpacked {
        // Nothing of a module that did not go in whole is left behind.
        let _ = clear(&staging);
        return Err(e);
    }
    let staged = crate::store::holds(adb, &described.id);
    if staged {
        // The update waits where the solution merges it at the next
        // start, and the flag beside the module served says to.
        if let Err(e) = crate::store::mark_update(adb, &described.id) {
            let _ = clear(&staging);
            return Err(e);
        }
    } else {
        let dest = modules.join(&described.id);
        if let Err(e) = fs::rename(&staging, &dest).with_context(|| format!("put {} in place", dest.display())) {
            let _ = clear(&staging);
            return Err(e);
        }
        perm::set_label(&dest, perm::SYSTEM)?;
    }
    Ok(Added { id: described.id, name: described.name, version: described.version, staged })
}

/// Where a module being installed is unpacked: the staging area of
/// `/data/adb` at `adb`, in a folder of the module's id.
pub fn staging(adb: &Path, id: &str) -> PathBuf {
    adb.join("modules_update").join(id)
}

/// A folder of the store, made where it is not there and labelled as
/// the system's own: a link or a file standing there is refused, never
/// followed or replaced.
fn make_store_dir(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => bail!("{} is no folder of its own, so no module is put through it", dir.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
            ensure!(real_dir(dir), "{} was not made a folder of its own", dir.display());
        }
        Err(e) => return Err(e).with_context(|| format!("look at {}", dir.display())),
    }
    perm::set_label(dir, perm::SYSTEM)
}

/// Take `path` away, whatever of the staging area's own it is: a link
/// or a file itself, a folder whole. Nothing is followed.
fn clear(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("look at {}", path.display())),
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path).with_context(|| format!("clear {}", path.display())),
        Ok(_) => fs::remove_file(path).with_context(|| format!("clear {}", path.display())),
    }
}

/// What a module's own prop says it is.
struct Described {
    id: String,
    name: String,
    version: Option<String>,
}

/// What a module's own prop says it is, read from the zip before anything of
/// it is unpacked: the id names the folder it goes in, so it is read first,
/// and a zip that holds no prop at its root, more than one, or one whose id
/// is no name, is no module.
fn describe(archive: &mut ZipArchive<File>, zip: &Path) -> Result<Described> {
    let text = read_entry(archive, zip, PROP, PROP_MAX)?;
    let Some(text) = text else { bail!("{} holds no {PROP} at its root", zip.display()) };
    let fields = module::fields(&text);
    let field = |key: &str| fields.get(key).map(|v| v.as_str()).filter(|v| !v.is_empty());
    let Some(id) = field("id") else { bail!("{PROP} names no id") };
    ensure!(module::valid_id(id), "{id:?} is no module's name");
    Ok(Described {
        id: id.to_string(),
        name: field("name").unwrap_or(id).to_string(),
        version: field("version").map(str::to_string),
    })
}

/// Refuse a module that puts nothing in place without its script,
/// which this recovery does not run: a legacy `install.sh` alone, or a
/// `customize.sh` that unpacks the zip itself.
fn refuse_script_only(archive: &mut ZipArchive<File>, zip: &Path, id: &str) -> Result<()> {
    if let Some(script) = read_entry(archive, zip, SCRIPT, SCRIPT_MAX)? {
        ensure!(
            !script.lines().any(|line| line.trim() == "SKIPUNZIP=1"),
            "{id} unpacks itself by its {SCRIPT} (SKIPUNZIP=1), and this recovery does not run module scripts"
        );
        return Ok(());
    }
    ensure!(
        read_entry(archive, zip, LEGACY, SCRIPT_MAX)?.is_none(),
        "{id} installs only by its {LEGACY}, and this recovery does not run module scripts"
    );
    Ok(())
}

/// The text of the one entry named `name` at the zip's root, none where
/// the zip holds no such entry; more than one is refused, so what was
/// checked is what is unpacked.
fn read_entry(archive: &mut ZipArchive<File>, zip: &Path, name: &str, max: u64) -> Result<Option<String>> {
    let mut found: Option<String> = None;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).with_context(|| format!("read {}", zip.display()))?;
        if entry.name().replace('\\', "/") != name {
            continue;
        }
        ensure!(found.is_none(), "{} holds {name} more than once", zip.display());
        ensure!(entry.size() <= max, "{name} in {} is too large to read", zip.display());
        let mut text = String::new();
        entry
            .by_ref()
            .take(max + 1)
            .read_to_string(&mut text)
            .with_context(|| format!("read {name} in {}", zip.display()))?;
        ensure!(text.len() as u64 <= max, "{name} in {} is too large to read", zip.display());
        found = Some(text);
    }
    Ok(found)
}

/// Every entry of the zip, checked before anything is written: a name
/// that reaches out of the module, a name twice, a link that points
/// out of it, a file under a link, or more than a module may hold are
/// all refused whole. The signature folder is no part of the module
/// and is left out.
fn checked(archive: &mut ZipArchive<File>, zip: &Path) -> Result<Vec<Entry>> {
    ensure!(archive.len() <= ENTRIES_MAX, "{} holds more entries than a module may", zip.display());
    let mut entries: Vec<Entry> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut links: HashSet<PathBuf> = HashSet::new();
    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let entry = archive.by_index(i).with_context(|| format!("read {}", zip.display()))?;
        let name = entry.name().replace('\\', "/");
        let Some(at) = enclosed(&name) else {
            bail!("{} in {} reaches out of the module", entry.name(), zip.display());
        };
        if at.starts_with("META-INF") {
            continue;
        }
        ensure!(seen.insert(at.clone()), "{} holds {} more than once", zip.display(), at.display());
        let kind = if entry.is_dir() {
            Kind::Dir
        } else if entry.unix_mode().is_some_and(|mode| mode & 0o170000 == 0o120000) {
            Kind::Link
        } else {
            Kind::File
        };
        if kind == Kind::Link {
            links.insert(at.clone());
        }
        ensure!(entry.size() <= FILE_MAX, "{} in {} is larger than a module file may be", at.display(), zip.display());
        total = total.checked_add(entry.size()).filter(|t| *t <= TOTAL_MAX).with_context(|| {
            format!("{} holds more than a module may", zip.display())
        })?;
        entries.push(Entry { at, kind, size: entry.size() });
    }
    // Nothing goes in under a link: where a link points is the module's
    // own business only as long as nothing is written through it.
    for entry in &entries {
        let mut ancestor = entry.at.parent();
        while let Some(parent) = ancestor {
            ensure!(
                !links.contains(parent),
                "{} in {} would be written through the link {}",
                entry.at.display(),
                zip.display(),
                parent.display()
            );
            ancestor = parent.parent();
        }
    }
    Ok(entries)
}

/// The path `name` names inside the module, where it names one: no
/// root, no `..` or `.` part, no empty part, no NUL. A trailing slash
/// of a folder is its own.
fn enclosed(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('\0') {
        return None;
    }
    let mut at = PathBuf::new();
    for part in name.trim_end_matches('/').split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        at.push(part);
    }
    // What was built is parts only; say so where the path is read.
    at.components().all(|c| matches!(c, Component::Normal(_))).then_some(at)
}

/// Unpack the checked entries into `staging`, a file at a time, until
/// `cancel` says to stop. Files are made new, never written through
/// anything already there, and no more is written than the zip said.
fn unpack(
    archive: &mut ZipArchive<File>,
    entries: &[Entry],
    staging: &Path,
    cancel: &AtomicBool,
    tell: &mut dyn FnMut(Told),
    total: u64,
) -> Result<()> {
    let mut done = 0;
    // Entries were checked in the zip's order, signature folder left
    // out; walk the zip again in that order and take them as they come.
    let mut checked = entries.iter();
    let mut next = checked.next();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).context("read the zip")?;
        let name = entry.name().replace('\\', "/");
        let Some(at) = enclosed(&name) else { continue };
        if at.starts_with("META-INF") {
            continue;
        }
        let Some(want) = next else { break };
        ensure!(want.at == at, "the zip changed as it was unpacked");
        next = checked.next();
        if cancel.load(Ordering::Relaxed) {
            return Err(Stopped.into());
        }
        let path = staging.join(&want.at);
        match want.kind {
            Kind::Dir => {
                fs::create_dir_all(&path).with_context(|| format!("make {}", path.display()))?;
                ensure!(real_dir(&path), "{} is no folder of its own", path.display());
            }
            Kind::Link => {
                let mut target = String::new();
                entry.read_to_string(&mut target).with_context(|| format!("read the link {}", want.at.display()))?;
                let target = target.trim_end_matches('\0');
                ensure!(
                    link_stays_inside(&want.at, target),
                    "the link {} points out of the module, to {target}",
                    want.at.display()
                );
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).with_context(|| format!("make {}", parent.display()))?;
                }
                std::os::unix::fs::symlink(target, &path)
                    .with_context(|| format!("link {} to {target}", path.display()))?;
                done += 1;
                tell(Told::Unpacked { done, total });
            }
            Kind::File => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).with_context(|| format!("make {}", parent.display()))?;
                }
                let mut written = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .with_context(|| format!("make {}", path.display()))?;
                let copied = io::copy(&mut entry.by_ref().take(want.size + 1), &mut written)
                    .with_context(|| format!("write {}", path.display()))?;
                ensure!(copied == want.size, "{} in the zip is not the size it said", want.at.display());
                drop(written);
                if let Some(mode) = entry.unix_mode() {
                    use std::os::unix::fs::PermissionsExt as _;
                    fs::set_permissions(&path, fs::Permissions::from_mode(mode & 0o777))
                        .with_context(|| format!("set the bits of {}", path.display()))?;
                }
                done += 1;
                tell(Told::Unpacked { done, total });
            }
        }
    }
    Ok(())
}

/// Whether a link at `at` in the module, pointing at `target`, stays
/// inside the module: a relative target that never climbs past the
/// module's root. An absolute target is out, wherever it names.
fn link_stays_inside(at: &Path, target: &str) -> bool {
    if target.is_empty() || target.contains('\0') || target.starts_with('/') || target.contains('\\') {
        return false;
    }
    let mut depth = at.parent().map_or(0, |p| p.components().count());
    for part in target.split('/') {
        match part {
            "" | "." => return false,
            ".." => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            _ => depth += 1,
        }
    }
    true
}

/// What the installers give the files of a module they unpacked: the bits,
/// the owner and the label of the system's own, then those of the folders the
/// system runs programs from, and of what it mounts over vendor. A label
/// that cannot be set stops the install and is said: a module the kernel
/// cannot read is no module, and the staging is cleared by the caller.
fn perms(dir: &Path) -> Result<()> {
    perm::tree(dir, 0o755, 0o644, (0, 0), perm::SYSTEM)?;
    for at in ["system/bin", "system/xbin", "system/system_ext/bin"] {
        let folder = dir.join(at);
        if real_dir(&folder) {
            perm::tree(&folder, 0o755, 0o755, (0, 2000), perm::SYSTEM)?;
        }
    }
    // KernelSU labels all of what a module mounts over vendor; Magisk's
    // installer labels its `bin` alone, which this covers.
    let vendor = dir.join("system/vendor");
    if real_dir(&vendor) {
        perm::tree(&vendor, 0o755, 0o755, (0, 2000), perm::VENDOR)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt as _;
    use zip::write::SimpleFileOptions;

    /// A module in a zip, as one comes: its prop, a script, a file under a
    /// folder, and a signature folder.
    fn module_zip(dir: &Path, prop: &str) -> PathBuf {
        let path = dir.join("module.zip");
        let mut w = zip::ZipWriter::new(File::create(&path).unwrap());
        let plain = SimpleFileOptions::default();
        let executable = plain.unix_permissions(0o755);
        w.add_directory("system/bin", plain).unwrap();
        w.start_file(PROP, plain).unwrap();
        w.write_all(prop.as_bytes()).unwrap();
        w.start_file(SCRIPT, executable).unwrap();
        w.write_all(b"#!/sbin/sh\n").unwrap();
        w.start_file("system/bin/tool", plain).unwrap();
        w.write_all(b"tool").unwrap();
        w.start_file("META-INF/com/google/android/update-binary", plain).unwrap();
        w.write_all(b"#!/sbin/sh\n").unwrap();
        w.finish().unwrap();
        path
    }

    fn zip_of(dir: &Path, files: &[(&str, &[u8])]) -> PathBuf {
        let path = dir.join("module.zip");
        let mut w = zip::ZipWriter::new(File::create(&path).unwrap());
        for (name, data) in files {
            w.start_file(*name, SimpleFileOptions::default()).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
        path
    }

    fn phone() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("adb/modules")).unwrap();
        dir
    }

    fn install(adb: &Path, zip: &Path) -> Result<Added> {
        add(adb, zip, &AtomicBool::new(false), &mut |_| {})
    }

    #[test]
    fn a_new_module_is_unpacked_into_the_folder_its_id_names() {
        let phone = phone();
        let adb = phone.path().join("adb");
        let dir = tempfile::tempdir().unwrap();
        let zip = module_zip(dir.path(), "id=zram\nname=Zram\nversion=1.2\n");
        let mut told = Vec::new();
        let added = add(&adb, &zip, &AtomicBool::new(false), &mut |t| told.push(t)).unwrap();
        assert_eq!(added, Added { id: "zram".into(), name: "Zram".into(), version: Some("1.2".into()), staged: false });
        let module = adb.join("modules/zram");
        assert_eq!(fs::read_to_string(module.join(PROP)).unwrap(), "id=zram\nname=Zram\nversion=1.2\n");
        assert_eq!(fs::read(module.join("system/bin/tool")).unwrap(), b"tool");
        assert!(module.join(SCRIPT).is_file(), "the script is unpacked with the module, and not run");
        assert!(!module.join("META-INF").exists(), "the signature folder is no part of the module");
        assert!(!adb.join("modules_update/zram").exists(), "the staging folder goes once the module is in place");
        assert_eq!(told.last(), Some(&Told::Unpacked { done: 3, total: 3 }), "three files, the signature folder not among them");
    }

    #[test]
    fn an_update_is_staged_for_the_next_start_and_the_old_module_stands() {
        let phone = phone();
        let adb = phone.path().join("adb");
        let old = adb.join("modules/zram");
        fs::create_dir_all(old.join("system/bin")).unwrap();
        fs::write(old.join(PROP), "id=zram\nname=Zram\nversion=1\n").unwrap();
        fs::write(old.join("system/bin/left-over"), b"served until the merge").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let zip = module_zip(dir.path(), "id=zram\nname=Zram\nversion=2\n");
        let added = install(&adb, &zip).unwrap();
        assert!(added.staged, "an update waits in modules_update");
        assert_eq!(fs::read(old.join("system/bin/left-over")).unwrap(), b"served until the merge");
        assert!(old.join("update").is_file(), "the flag tells the solution to merge it");
        assert_eq!(
            fs::read_to_string(adb.join("modules_update/zram").join(PROP)).unwrap(),
            "id=zram\nname=Zram\nversion=2\n"
        );
    }

    #[test]
    fn the_files_are_given_the_bits_the_installers_give_them() {
        let phone = phone();
        let adb = phone.path().join("adb");
        let dir = tempfile::tempdir().unwrap();
        let zip = module_zip(dir.path(), "id=zram\nname=Zram\n");
        install(&adb, &zip).unwrap();
        let module = adb.join("modules/zram");
        let bits = |at: &str| fs::metadata(module.join(at)).unwrap().permissions().mode() & 0o777;
        assert_eq!(bits(PROP), 0o644, "a file of the module is readable");
        assert_eq!(bits("system/bin"), 0o755, "a folder it mounts is walked into");
        assert_eq!(bits("system/bin/tool"), 0o755, "a program it mounts is run");
    }

    #[test]
    fn a_zip_that_is_no_module_is_refused_and_leaves_nothing() {
        let phone = phone();
        let adb = phone.path().join("adb");
        let dir = tempfile::tempdir().unwrap();
        for (files, why) in [
            (vec![(PROP, &b"name=No id\n"[..])], "no id"),
            (vec![(PROP, &b"id=1bad\nname=Bad\n"[..])], "no name"),
            (vec![("readme.txt", &b"nothing"[..])], "no prop"),
            (vec![("sub/module.prop", &b"id=zram\n"[..])], "no prop at the root"),
        ] {
            let zip = zip_of(dir.path(), &files);
            assert!(install(&adb, &zip).is_err(), "{why}");
            assert!(
                !adb.join("modules_update").exists()
                    || fs::read_dir(adb.join("modules_update")).unwrap().next().is_none(),
                "{why}"
            );
        }
    }

    #[test]
    fn a_module_only_its_script_could_install_is_refused_not_half_installed() {
        let phone = phone();
        let adb = phone.path().join("adb");
        let dir = tempfile::tempdir().unwrap();
        let skip = zip_of(
            dir.path(),
            &[
                (PROP, &b"id=zram\nname=Zram\n"[..]),
                (SCRIPT, &b"SKIPUNZIP=1\n"[..]),
                ("system/bin/tool", &b"tool"[..]),
            ],
        );
        assert!(install(&adb, &skip).is_err(), "SKIPUNZIP needs the script");
        let legacy = zip_of(
            dir.path(),
            &[(PROP, &b"id=zram\nname=Zram\n"[..]), (LEGACY, &b"on_install() { :; }\n"[..])],
        );
        assert!(install(&adb, &legacy).is_err(), "a legacy module needs its script");
        assert!(!adb.join("modules/zram").exists());
        // No script at all is a plain files module, and installs.
        let plain = zip_of(dir.path(), &[(PROP, &b"id=zram\nname=Zram\n"[..]), ("system.prop", &b"a=b\n"[..])]);
        assert!(install(&adb, &plain).is_ok());
    }

    #[test]
    fn a_name_that_reaches_out_of_the_module_is_no_name_a_zip_may_carry() {
        let phone = phone();
        let adb = phone.path().join("adb");
        let dir = tempfile::tempdir().unwrap();
        for bad in ["../outside", "system/../../outside", "/outside", "system\\..\\..\\outside", "./outside"] {
            let zip = zip_of(
                dir.path(),
                &[(PROP, &b"id=zram\nname=Zram\n"[..]), (SCRIPT, &b"#!/sbin/sh\n"[..]), (bad, &b"out"[..])],
            );
            assert!(install(&adb, &zip).is_err(), "{bad}");
            assert!(!adb.join("modules/zram").exists(), "{bad}");
        }
        assert!(!dir.path().join("outside").exists());
    }

    #[test]
    fn a_link_out_of_the_module_or_written_through_is_refused() {
        let phone = phone();
        let adb = phone.path().join("adb");
        let dir = tempfile::tempdir().unwrap();
        let link_zip = |target: &str, extra: Option<&str>| {
            let path = dir.path().join("module.zip");
            let mut w = zip::ZipWriter::new(File::create(&path).unwrap());
            let plain = SimpleFileOptions::default();
            w.start_file(PROP, plain).unwrap();
            w.write_all(b"id=zram\nname=Zram\n").unwrap();
            w.add_symlink("system", target, plain).unwrap();
            if let Some(extra) = extra {
                w.start_file(extra, plain).unwrap();
                w.write_all(b"evil").unwrap();
            }
            w.finish().unwrap();
            path
        };
        assert!(install(&adb, &link_zip("/data/adb/modules", None)).is_err(), "an absolute link is out");
        assert!(install(&adb, &link_zip("../../outside", None)).is_err(), "a climbing link is out");
        assert!(install(&adb, &link_zip("real", Some("system/evil"))).is_err(), "nothing is written through a link");
        assert!(!adb.join("modules/zram").exists());
        // A link that stays inside, written through by nothing, installs.
        let path = dir.path().join("module.zip");
        let mut w = zip::ZipWriter::new(File::create(&path).unwrap());
        let plain = SimpleFileOptions::default();
        w.start_file(PROP, plain).unwrap();
        w.write_all(b"id=zram\nname=Zram\n").unwrap();
        w.start_file("real/tool", plain).unwrap();
        w.write_all(b"tool").unwrap();
        w.add_symlink("alias", "real/tool", plain).unwrap();
        w.finish().unwrap();
        install(&adb, &path).unwrap();
        assert_eq!(fs::read(adb.join("modules/zram/alias")).unwrap(), b"tool");
    }

    #[test]
    fn a_staging_link_is_cleared_itself_and_never_followed() {
        let phone = phone();
        let adb = phone.path().join("adb");
        let victim = phone.path().join("victim");
        fs::create_dir(&victim).unwrap();
        fs::write(victim.join("kept"), b"kept").unwrap();
        fs::create_dir_all(adb.join("modules_update")).unwrap();
        std::os::unix::fs::symlink(&victim, adb.join("modules_update/zram")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let zip = module_zip(dir.path(), "id=zram\nname=Zram\n");
        install(&adb, &zip).unwrap();
        assert_eq!(fs::read(victim.join("kept")).unwrap(), b"kept", "the link's target was not cleared");
        assert!(adb.join("modules/zram").is_dir());
    }

    #[test]
    fn an_install_stopped_leaves_none_of_it() {
        let phone = phone();
        let adb = phone.path().join("adb");
        let dir = tempfile::tempdir().unwrap();
        let zip = module_zip(dir.path(), "id=zram\nname=Zram\n");
        let cancel = AtomicBool::new(true);
        let stopped = add(&adb, &zip, &cancel, &mut |_| {});
        assert!(stopped.is_err_and(|e| e.is::<Stopped>()));
        assert!(!adb.join("modules/zram").exists());
        assert!(!staging(&adb, "zram").exists(), "the staging folder goes too");
    }
}
