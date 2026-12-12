//! One module: what its `module.prop` says of it, how the solution was told
//! to treat it, and how much room it takes.
//!
//! Ported from venti1112/skyward-hummer commit 3119c43.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// The file a module's folder names it by, a line a field of it.
pub const PROP: &str = "module.prop";

/// Files beside it that tell the solution what to do with the module: leave
/// it out of the next start, take it away at that start, merge the update
/// staged for it, and mount nothing of it over the system.
pub const DISABLE: &str = "disable";
pub const REMOVE: &str = "remove";
pub const UPDATE: &str = "update";
pub const SKIP_MOUNT: &str = "skip_mount";

/// A module, as the store found it and the pages show it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Module {
    /// Its folder's name under `/data/adb/modules`, which is the id the
    /// solution knows it by.
    pub id: String,
    /// The name it goes by, its own or else its id.
    pub name: String,
    pub version: Option<String>,
    pub version_code: Option<u32>,
    pub author: Option<String>,
    pub description: Option<String>,
    /// The solution is told to leave it out of the next start.
    pub disabled: bool,
    /// The solution is told to take it away at the next start.
    pub removing: bool,
    /// The update staged for it is merged at the next start.
    pub merging: bool,
    /// It mounts nothing of its own over the system.
    pub skip_mount: bool,
    /// It runs a script of its own from the manager, `action.sh`.
    pub has_action: bool,
    /// It serves a page of its own from `webroot`.
    pub has_web: bool,
    /// How many bytes the files in it take.
    pub size: u64,
}

impl Module {
    /// Read the module in `dir`, which the store names `id`.
    pub fn read(dir: &Path, id: &str) -> Result<Module> {
        // A prop that is a link is not read through: what it points at is
        // not the module's own saying.
        let prop = dir.join(PROP);
        let meta = fs::symlink_metadata(&prop).with_context(|| format!("look at {} of {id}", prop.display()))?;
        anyhow::ensure!(meta.is_file(), "{} of {id} is no file of its own", prop.display());
        anyhow::ensure!(meta.len() <= 256 * 1024, "{} of {id} is too large to be a prop", prop.display());
        let text = fs::read_to_string(&prop).with_context(|| format!("read {} of {id}", prop.display()))?;
        let props = fields(&text);
        let get = |key: &str| props.get(key).map(|v| v.as_str()).filter(|v| !v.is_empty()).map(str::to_string);
        Ok(Module {
            id: id.to_string(),
            name: get("name").unwrap_or_else(|| id.to_string()),
            version: get("version"),
            version_code: get("versionCode").and_then(|code| code.parse().ok()),
            author: get("author"),
            description: get("description"),
            disabled: fs::symlink_metadata(dir.join(DISABLE)).is_ok(),
            removing: fs::symlink_metadata(dir.join(REMOVE)).is_ok(),
            merging: fs::symlink_metadata(dir.join(UPDATE)).is_ok(),
            skip_mount: fs::symlink_metadata(dir.join(SKIP_MOUNT)).is_ok(),
            has_action: dir.join("action.sh").is_file(),
            has_web: dir.join("webroot/index.html").is_file(),
            size: size(dir),
        })
    }
}

/// Whether `id` is one a module may be named: a letter, then letters,
/// digits, dots, underscores or hyphens, as the solutions themselves ask.
pub fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// What `module.prop` holds: a field a line, `key=value`, with the lines
/// that are blank or start with a `#` left out.
pub fn fields(text: &str) -> BTreeMap<String, String> {
    let mut props = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        props.insert(key.trim().to_string(), value.trim().to_string());
    }
    props
}

/// How many bytes the files under `dir` take, links not followed.
fn size(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    let mut total = 0;
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            total += size(&entry.path());
        } else if kind.is_file() {
            total += entry.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    fn module(prop: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("busybox");
        fs::create_dir(&path).unwrap();
        fs::write(path.join(PROP), prop).unwrap();
        (dir, path)
    }

    #[test]
    fn a_module_is_what_its_prop_says_of_it() {
        let (_dir, path) = module(
            "# A comment.\n\nid=busybox\nname=Busybox for Android\nversion=1.36.1\nversionCode=13601\nauthor=osm0sis\ndescription=The Swiss army knife, as a module.\n",
        );
        let m = Module::read(&path, "busybox").unwrap();
        assert_eq!(m.name, "Busybox for Android");
        assert_eq!(m.version.as_deref(), Some("1.36.1"));
        assert_eq!(m.version_code, Some(13601));
        assert_eq!(m.author.as_deref(), Some("osm0sis"));
        assert!(m.description.is_some_and(|d| d.starts_with("The Swiss army knife")));
        let flags = (m.disabled, m.removing, m.merging, m.skip_mount, m.has_action, m.has_web);
        assert_eq!(flags, (false, false, false, false, false, false), "nothing is told of it, and it does nothing of its own");
    }

    #[test]
    fn a_field_may_hold_an_equals_sign_and_carries_no_quotes_of_its_own() {
        let (_dir, path) = module("id=zram\nname=Zram\ndescription=a=b, not a key\r\n");
        let m = Module::read(&path, "zram").unwrap();
        assert_eq!(m.description.as_deref(), Some("a=b, not a key"), "the carriage return goes");
        assert_eq!(m.version, None, "a module without a version is one still");
    }

    #[test]
    fn the_files_beside_the_prop_tell_how_the_solution_treats_it() {
        let (_dir, path) = module("id=zram\nname=Zram\n");
        for flag in [DISABLE, REMOVE, UPDATE, SKIP_MOUNT] {
            fs::write(path.join(flag), b"").unwrap();
        }
        fs::write(path.join("action.sh"), b"#!/sbin/sh\n").unwrap();
        fs::create_dir(path.join("webroot")).unwrap();
        fs::write(path.join("webroot/index.html"), b"<html></html>").unwrap();
        let m = Module::read(&path, "zram").unwrap();
        let flags = (m.disabled, m.removing, m.merging, m.skip_mount, m.has_action, m.has_web);
        assert_eq!(flags, (true, true, true, true, true, true));
    }

    #[test]
    fn a_module_takes_the_room_its_files_take() {
        let (_dir, path) = module("id=zram\nname=Zram\n");
        let mut file = fs::File::create(path.join("zram.sh")).unwrap();
        file.write_all(&[0u8; 500]).unwrap();
        fs::create_dir_all(path.join("system/bin")).unwrap();
        let mut deep = fs::File::create(path.join("system/bin/tool")).unwrap();
        deep.write_all(&[0u8; 24]).unwrap();
        let prop = fs::metadata(path.join(PROP)).unwrap().len();
        assert_eq!(Module::read(&path, "zram").unwrap().size, 524 + prop);
    }

    #[test]
    fn a_name_is_a_letter_then_letters_digits_dots_underscores_and_hyphens() {
        for good in ["busybox", "a", "zram_1.2", "A-b.c_d9"] {
            assert!(valid_id(good), "{good} is a name");
        }
        for bad in ["", "1zram", ".hidden", "z ram", "zram/../x", "zrám", "zsü"] {
            assert!(!valid_id(bad), "{bad:?} is no name");
        }
    }
}
