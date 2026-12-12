//! The root solution the installed system runs, and the modules it serves.
//! Magisk, KernelSU and APatch keep them alike: one folder a module
//! under `/data/adb/modules`, its `module.prop` naming it, and a file beside
//! it for each way the solution is told to leave it out of the next start,
//! so one reader serves them all.
//!
//! Ported from venti1112/skyward-hummer commit 3119c43. Two things of
//! that port are deliberately not here: a module's own script is never
//! run (there is no `script` module, and an install that only its
//! script could carry out is refused), and APatch's `apd` is never
//! executed to ask its version, so APatch shows without one. Nothing
//! here knows a second system or a phone's own parameters.

use anyhow::Result;
use std::fs;
use std::path::Path;

pub mod install;
pub mod module;
pub mod perm;
pub mod store;

pub use module::Module;
pub use store::{disable_all, modules_at, set_enabled, set_removing};

/// Where the data partition is, and where the root solutions keep what is
/// theirs in it.
pub const DATA: &str = "/data";
/// The modules the solution serves: a folder each.
pub const MODULES: &str = "/data/adb/modules";
/// Where an update of a module already served is staged until the
/// solution merges it at the next start.
pub const STAGING: &str = "/data/adb/modules_update";

/// Work stopped as it was asked to be.
#[derive(Debug)]
pub struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stopped")
    }
}

impl std::error::Error for Stopped {}

/// The root solution the phone's system runs, as far as what it keeps under
/// `/data/adb` tells it apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Solution {
    Magisk,
    /// KernelSU and the forks of it — SukiSU among them — which keep its
    /// folder and go by its name, as the system's own manager shows them.
    KernelSu,
    APatch,
}

impl Solution {
    /// The name the solution goes by, which it keeps in every language.
    pub fn name(self) -> &'static str {
        match self {
            Solution::Magisk => "Magisk",
            Solution::KernelSu => "KernelSU",
            Solution::APatch => "APatch",
        }
    }
}

/// The solution installed, and its version where one is kept in a file the
/// recovery can read, with the code its scripts read beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub solution: Solution,
    pub version: Option<String>,
    pub version_code: Option<u32>,
}

/// What the pages show: the solution installed, if the phone has one, and
/// the modules it serves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Store {
    pub installed: Option<Installed>,
    pub modules: Vec<Module>,
}

impl Store {
    /// Read the solution and the modules under the data partition at `base`.
    pub fn read_at(base: &Path) -> Result<Store> {
        let adb = base.join("adb");
        Ok(Store { installed: installed_at(&adb), modules: modules_at(&adb)? })
    }

    /// Read them under the data partition of the phone.
    pub fn read() -> Result<Store> {
        Store::read_at(Path::new(DATA))
    }
}

/// Whether `path` is a folder of its own, and not a link to one: what
/// the store is read and written through is never a link, so a link
/// planted under `/data/adb` cannot send a flag or a module elsewhere.
pub(crate) fn real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Whether `path` is a file of its own, and not a link to one.
pub(crate) fn real_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// The solution that keeps its files in `adb`, the folder `/data/adb` of the
/// data partition: none where the phone's system runs without one.
///
/// Each keeps a folder of its own name there. SukiSU keeps KernelSU's, and
/// what it adds to it is its own: it is KernelSU to whatever reads the
/// folder, its manager on the phone included, and is named so here.
pub fn installed_at(adb: &Path) -> Option<Installed> {
    if real_dir(&adb.join("magisk")) {
        let (version, version_code) = magisk_version(&adb.join("magisk"));
        return Some(Installed { solution: Solution::Magisk, version, version_code });
    }
    if real_dir(&adb.join("ap")) {
        return Some(Installed { solution: Solution::APatch, version: None, version_code: None });
    }
    if real_dir(&adb.join("ksu")) {
        return Some(Installed { solution: Solution::KernelSu, version: None, version_code: None });
    }
    None
}

/// The version Magisk's installer wrote into its own functions file, as
/// `MAGISK_VER='27.0'`, and the code beside it, as `MAGISK_VER_CODE=27000`:
/// none of either where that file is not there or says nothing.
fn magisk_version(dir: &Path) -> (Option<String>, Option<u32>) {
    let file = dir.join("util_functions.sh");
    if !real_file(&file) {
        return (None, None);
    }
    let Ok(text) = fs::read_to_string(&file) else { return (None, None) };
    let field = |key: &str| {
        text.lines().find_map(|line| {
            let line = line.trim().trim_start_matches("export ").trim();
            let rest = line.strip_prefix(key)?.strip_prefix('=')?;
            let value = rest.trim().trim_matches(['"', '\'']);
            (!value.is_empty()).then(|| value.to_string())
        })
    };
    let code = field("MAGISK_VER_CODE").and_then(|code| code.parse().ok());
    (field("MAGISK_VER"), code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn adb() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("adb")).unwrap();
        dir
    }

    #[test]
    fn each_solution_is_told_by_the_folder_it_keeps() {
        let phone = adb();
        let adb = phone.path().join("adb");
        assert_eq!(installed_at(&adb), None, "nothing there, no solution");
        fs::create_dir(adb.join("ap")).unwrap();
        assert_eq!(installed_at(&adb).map(|i| i.solution), Some(Solution::APatch));
        fs::create_dir(adb.join("ksu")).unwrap();
        assert_eq!(installed_at(&adb).map(|i| i.solution), Some(Solution::APatch), "APatch comes first");
        fs::remove_dir(adb.join("ap")).unwrap();
        assert_eq!(installed_at(&adb).map(|i| i.solution), Some(Solution::KernelSu));
        // SukiSU keeps KernelSU's folder and name, and its own files beside
        // them: it is KernelSU to every reader of the folder.
        fs::write(adb.join("ksu/susfs_config"), b"").unwrap();
        assert_eq!(installed_at(&adb).map(|i| i.solution), Some(Solution::KernelSu));
        fs::create_dir(adb.join("magisk")).unwrap();
        assert_eq!(installed_at(&adb).map(|i| i.solution), Some(Solution::Magisk), "Magisk comes first of all");
    }

    #[test]
    fn magisks_version_is_read_from_the_file_its_installer_wrote() {
        let phone = adb();
        let adb = phone.path().join("adb");
        let magisk = adb.join("magisk");
        fs::create_dir(&magisk).unwrap();
        assert_eq!(installed_at(&adb).expect("Magisk").version, None, "no functions file, no version");
        fs::write(
            magisk.join("util_functions.sh"),
            b"# Magisk's own functions.\nMAGISK_VER_CODE=27000\nexport MAGISK_VER='27.0'\n",
        )
        .unwrap();
        let found = installed_at(&adb).expect("Magisk");
        assert_eq!((found.version.as_deref(), found.version_code), (Some("27.0"), Some(27000)));
        fs::write(magisk.join("util_functions.sh"), b"#!/sbin/sh\n").unwrap();
        let found = installed_at(&adb).expect("Magisk");
        assert_eq!((found.version, found.version_code), (None, None), "said nothing of its version");
    }

    #[test]
    fn the_store_is_the_solution_and_the_modules_beside_it() {
        let phone = adb();
        let adb = phone.path().join("adb");
        fs::create_dir(adb.join("magisk")).unwrap();
        let module = adb.join("modules/busybox");
        fs::create_dir_all(&module).unwrap();
        fs::write(module.join("module.prop"), b"id=busybox\nname=Busybox\nversion=1.36\n").unwrap();
        let store = Store::read_at(phone.path()).unwrap();
        assert_eq!(store.installed.map(|i| i.solution), Some(Solution::Magisk));
        assert_eq!(store.modules.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["busybox"]);
    }
}
