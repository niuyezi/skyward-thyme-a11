//! The folders under `/data/adb/modules`, each a module, and what the pages
//! tell the solution to do with them: a `disable` file leaves a module out
//! of the next start, a `remove` file has it taken away at that start.
//!
//! Ported from venti1112/skyward-hummer commit 3119c43, with the way
//! through the folders hardened for this fork: no link under `/data/adb`
//! is followed to read or write a module or a flag, and a flag whose
//! SELinux label cannot be set is still left standing — the failure is
//! written to the kernel log, never a crash and never silent.

use crate::module::{self, DISABLE, Module, PROP, REMOVE};
use crate::{real_dir, real_file};
use anyhow::{bail, ensure, Context, Result};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

/// The modules the solution serves, under the `/data/adb` of the data
/// partition at `adb`: a folder with a `module.prop`, the rest left out as
/// the solutions themselves leave it out.
pub fn modules_at(adb: &Path) -> Result<Vec<Module>> {
    let dir = adb.join("modules");
    match fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("look at {}", dir.display())),
        Ok(meta) if !meta.is_dir() => {
            bail!("{} is no folder of its own, so no module is read through it", dir.display())
        }
        Ok(_) => {}
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry.with_context(|| format!("read {}", dir.display()))?;
        let Ok(kind) = entry.file_type() else { continue };
        // A linked folder is not a module here: what it points at is not
        // under the store, and no flag is ever written through it.
        if !kind.is_dir() {
            continue;
        }
        let Some(id) = entry.file_name().to_str().map(str::to_string) else { continue };
        if !module::valid_id(&id) || !real_file(&entry.path().join(PROP)) {
            continue;
        }
        // A module whose `module.prop` cannot be read is no module the
        // pages can show, and no module the solution serves either.
        if let Ok(m) = Module::read(&entry.path(), &id) {
            found.push(m);
        }
    }
    found.sort_by_cached_key(|m| (m.name.to_lowercase(), m.id.clone()));
    Ok(found)
}

/// Leave the module out of the next start, or serve it again: the file
/// `disable` beside it says which, as every solution reads it.
pub fn set_enabled(adb: &Path, id: &str, on: bool) -> Result<()> {
    let dir = dir_of(adb, id)?;
    set_flag(&dir.join(DISABLE), !on)
}

/// Have the solution take the module away at the next start, or not: the
/// file `remove` beside it says which.
pub fn set_removing(adb: &Path, id: &str, on: bool) -> Result<()> {
    let dir = dir_of(adb, id)?;
    set_flag(&dir.join(REMOVE), on)
}

/// Leave every module out of the next start, for a system a module keeps
/// from starting at all; gives how many were served. One that cannot be
/// told does not stop the others being told: what went wrong is said
/// once all of them have been tried.
pub fn disable_all(adb: &Path) -> Result<usize> {
    let mut count = 0;
    let mut failed: Option<anyhow::Error> = None;
    for m in modules_at(adb)? {
        if m.disabled {
            continue;
        }
        match set_enabled(adb, &m.id, false) {
            Ok(()) => count += 1,
            Err(e) => {
                let _ = skyward_sys::kmsg(&format!("the module {} was not left out: {e:#}", m.id));
                failed.get_or_insert(e);
            }
        }
    }
    match failed {
        Some(e) => Err(e.context(format!("{count} modules were left out, and one was not"))),
        None => Ok(count),
    }
}

/// The folder of the module `id`, which has to be one the store holds:
/// the store and the folder are folders of their own, never links, and
/// the prop a file of its own.
fn dir_of(adb: &Path, id: &str) -> Result<PathBuf> {
    ensure!(module::valid_id(id), "{id:?} is no module's name");
    let modules = adb.join("modules");
    ensure!(real_dir(&modules), "{} is no folder of its own", modules.display());
    let dir = modules.join(id);
    ensure!(real_dir(&dir), "{id} is not a module the solution serves");
    ensure!(real_file(&dir.join(PROP)), "{id} is not a module the solution serves");
    Ok(dir)
}

/// Leave the flag file standing, or take it away. A link standing where
/// the flag goes is taken away itself and never written through; a
/// folder there is refused. Taking a flag away removes the link itself
/// where one stands, which is the same telling.
fn set_flag(flag: &Path, standing: bool) -> Result<()> {
    match (standing, fs::symlink_metadata(flag)) {
        (true, Ok(meta)) if meta.is_file() => Ok(()),
        (true, Ok(meta)) if meta.is_symlink() => {
            fs::remove_file(flag).with_context(|| format!("remove the link {}", flag.display()))?;
            touch(flag)
        }
        (true, Ok(_)) => bail!("{} is no file a flag can stand as", flag.display()),
        (true, Err(e)) if e.kind() == std::io::ErrorKind::NotFound => touch(flag),
        (true, Err(e)) => Err(e).with_context(|| format!("look at {}", flag.display())),
        (false, Ok(meta)) if meta.is_dir() => bail!("{} is a folder, not a flag to take away", flag.display()),
        (false, Ok(_)) => fs::remove_file(flag).with_context(|| format!("remove {}", flag.display())),
        (false, Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        (false, Err(e)) => Err(e).with_context(|| format!("look at {}", flag.display())),
    }
}

/// Make the flag file, empty, and give it the label the module's files
/// carry. The label is best-effort here: a policy that refuses it does
/// not undo the telling, and the refusal is written to the kernel log
/// so it is not lost.
fn touch(path: &Path) -> Result<()> {
    touch_labelling(path, |path| crate::perm::set_label(path, crate::perm::SYSTEM))
}

fn touch_labelling(path: &Path, label: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("write {}", path.display()))?;
    if let Err(e) = label(path) {
        let _ = skyward_sys::kmsg(&format!(
            "the flag {} stands, but its SELinux label was not set: {e:#}",
            path.display()
        ));
    }
    Ok(())
}

/// Whether `id` names a module the store holds, as an install of one has to
/// know before it takes its folder.
pub fn holds(adb: &Path, id: &str) -> bool {
    dir_of(adb, id).is_ok()
}

/// The `update` flag beside a module already served, telling the
/// solution to merge what was staged for it at the next start.
pub(crate) fn mark_update(adb: &Path, id: &str) -> Result<()> {
    let dir = dir_of(adb, id)?;
    set_flag(&dir.join(module::UPDATE), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A phone with a solution and the modules named, each with a prop.
    fn phone(ids: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("adb/modules")).unwrap();
        for id in ids {
            let module = dir.path().join("adb/modules").join(id);
            fs::create_dir(&module).unwrap();
            fs::write(module.join(PROP), format!("id={id}\nname={id}\n")).unwrap();
        }
        dir
    }

    #[test]
    fn the_store_is_the_folders_with_a_prop_and_nothing_else() {
        let phone = phone(&["busybox", "zram"]);
        let adb = phone.path().join("adb");
        fs::create_dir(adb.join("modules/not-a-module")).unwrap();
        fs::write(adb.join("modules/a-file"), b"").unwrap();
        fs::create_dir(adb.join("modules/.git")).unwrap();
        fs::write(adb.join("modules/.git/module.prop"), b"id=git\n").unwrap();
        let found = modules_at(&adb).unwrap();
        assert_eq!(found.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["busybox", "zram"], "by name");
        assert!(found.iter().all(|m| m.size > 0), "each takes the room of its prop");
    }

    #[test]
    fn a_store_without_modules_is_an_empty_one() {
        let phone = phone(&[]);
        assert_eq!(modules_at(&phone.path().join("adb")).unwrap(), []);
        fs::remove_dir(phone.path().join("adb/modules")).unwrap();
        assert_eq!(modules_at(&phone.path().join("adb")).unwrap(), [], "no folder, nothing served");
    }

    #[test]
    fn disabling_a_module_leaves_the_file_the_solution_reads_and_enabling_it_takes_the_file_away() {
        let phone = phone(&["zram"]);
        let adb = phone.path().join("adb");
        let flag = adb.join("modules/zram/disable");
        set_enabled(&adb, "zram", false).unwrap();
        assert!(flag.is_file());
        assert!(modules_at(&adb).unwrap()[0].disabled);
        set_enabled(&adb, "zram", false).unwrap();
        assert!(flag.is_file(), "told twice, it stands as told once");
        set_enabled(&adb, "zram", true).unwrap();
        assert!(!flag.exists());
        set_enabled(&adb, "zram", true).unwrap();
        assert!(!flag.exists(), "served twice, it stands as served once");
    }

    #[test]
    fn removing_a_module_is_told_the_same_way_and_put_off_the_same_way() {
        let phone = phone(&["zram"]);
        let adb = phone.path().join("adb");
        let flag = adb.join("modules/zram/remove");
        assert!(!modules_at(&adb).unwrap()[0].removing);
        set_removing(&adb, "zram", true).unwrap();
        assert!(flag.is_file());
        assert!(modules_at(&adb).unwrap()[0].removing);
        set_removing(&adb, "zram", false).unwrap();
        assert!(!flag.exists());
        assert!(!modules_at(&adb).unwrap()[0].removing);
    }

    #[test]
    fn every_module_is_left_out_at_once_and_a_module_left_out_already_is_not_told_again() {
        let phone = phone(&["busybox", "zram", "vim"]);
        let adb = phone.path().join("adb");
        set_enabled(&adb, "vim", false).unwrap();
        assert_eq!(disable_all(&adb).unwrap(), 2, "the one already left out is not among them");
        let all = modules_at(&adb).unwrap();
        assert!(all.iter().all(|m| m.disabled));
    }

    #[test]
    fn only_a_module_the_store_holds_is_worked_on_and_no_name_reaches_out_of_it() {
        let phone = phone(&["zram"]);
        let adb = phone.path().join("adb");
        for bad in ["", "nope", "../zram", "zram/../zram", ".hidden"] {
            assert!(set_enabled(&adb, bad, false).is_err(), "{bad:?} is no module there");
        }
        assert!(!holds(&adb, "nope"));
        assert!(holds(&adb, "zram"));
        assert!(!adb.join("modules/zram/disable").exists(), "nothing was written for a name that is none");
    }

    #[test]
    fn no_link_is_followed_to_a_module_a_prop_or_a_flag() {
        let phone = phone(&["zram"]);
        let adb = phone.path().join("adb");
        // A linked module folder is not listed and cannot be told.
        let elsewhere = phone.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join(PROP), "id=linked\nname=linked\n").unwrap();
        std::os::unix::fs::symlink(&elsewhere, adb.join("modules/linked")).unwrap();
        assert_eq!(modules_at(&adb).unwrap().iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["zram"]);
        assert!(set_enabled(&adb, "linked", false).is_err());
        // A linked prop is not a module either.
        let prop_link = adb.join("modules/proplink");
        fs::create_dir(&prop_link).unwrap();
        std::os::unix::fs::symlink(adb.join("modules/zram").join(PROP), prop_link.join(PROP)).unwrap();
        assert!(!holds(&adb, "proplink"));
        // A link where the flag goes is replaced itself, never written
        // through: what it pointed at keeps its content.
        let victim = phone.path().join("victim");
        fs::write(&victim, b"kept").unwrap();
        std::os::unix::fs::symlink(&victim, adb.join("modules/zram/disable")).unwrap();
        set_enabled(&adb, "zram", false).unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"kept", "the link's target was not truncated");
        assert!(real_file(&adb.join("modules/zram/disable")), "the flag is a file of its own");
        // A linked store is refused outright, not read as empty.
        let linked_adb = phone.path().join("linked-adb");
        fs::create_dir(&linked_adb).unwrap();
        std::os::unix::fs::symlink(adb.join("modules"), linked_adb.join("modules")).unwrap();
        assert!(modules_at(&linked_adb).is_err());
    }

    #[test]
    fn a_label_that_will_not_be_set_leaves_the_flag_standing() {
        let dir = tempfile::tempdir().unwrap();
        let flag = dir.path().join("disable");
        touch_labelling(&flag, |_| Err(anyhow::anyhow!("label refused"))).unwrap();
        assert!(flag.is_file(), "the telling stands without its label");
    }

    #[test]
    fn a_folder_where_a_flag_goes_counts_as_told_and_the_others_are_still_left_out() {
        let phone = phone(&["busybox", "zram"]);
        let adb = phone.path().join("adb");
        // Whatever stands where the flag goes, the solution reads the
        // module as left out; telling it again is refused, not followed.
        fs::create_dir(adb.join("modules/busybox/disable")).unwrap();
        assert!(set_removing(&adb, "busybox", true).is_ok());
        assert_eq!(disable_all(&adb).unwrap(), 1, "only zram was still served");
        assert!(adb.join("modules/zram/disable").is_file());
        assert!(set_flag(&adb.join("modules/busybox/disable"), false).is_err(), "a folder is no flag to take away");
    }
}
