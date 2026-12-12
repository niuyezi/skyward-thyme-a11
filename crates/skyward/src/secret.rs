//! The screen lock the user asked the recovery to keep, so that the
//! owner's files open at the next start without a word typed: it lives
//! beside the settings on /metadata, which opens without a screen lock
//! and is there before the data partition is. Root's alone, in plain
//! text as the page that asks for it says: anyone who can read
//! /metadata can read it, which is the price of the convenience and
//! why it is off unless asked for twice. It is never written to a log.
//!
//! Ported from venti1112/skyward-hummer commit 624c28b, with the
//! /metadata writing adapted to this fork (see `kept.rs`).

use crate::kept;
use anyhow::Result;
use std::path::Path;

const FILE: &str = "unlock";

/// The screen lock kept, where one is: the control it answers with as
/// it was typed, which is what the owner's own files open with. One
/// that cannot be read is none, and why goes to the kernel log without
/// the lock itself.
pub fn read() -> Option<String> {
    match kept::with_metadata(|| read_in(Path::new(kept::FOLDER))) {
        Ok(code) => code,
        Err(e) => {
            let _ = skyward_sys::kmsg(&format!("the screen lock kept was not read: {e:#}"));
            None
        }
    }
}

fn read_in(folder: &Path) -> Result<Option<String>> {
    let Some(bytes) = kept::read_private(folder, FILE)? else { return Ok(None) };
    let text = String::from_utf8_lossy(&bytes);
    let code = text.trim_end_matches(['\n', '\r']);
    Ok((!code.is_empty()).then(|| code.to_string()))
}

/// Keep `code` for the starts to come. Called only once the code has
/// opened the owner's files, so a wrong one is never written down; a
/// /metadata that will not take it is reported by the caller and the
/// decryption it followed stands either way.
pub fn write(code: &str) -> Result<()> {
    kept::with_writable(|| write_in(Path::new(kept::FOLDER), code))
}

fn write_in(folder: &Path, code: &str) -> Result<()> {
    kept::write_private(folder, FILE, code.as_bytes())
}

/// Take the kept screen lock away: none is left for the starts to come.
pub fn forget() -> Result<()> {
    kept::with_writable(|| kept::remove_private(Path::new(kept::FOLDER), FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_kept_is_read_back_as_it_was_typed() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_in(dir.path()).unwrap(), None);
        write_in(dir.path(), "1258").unwrap();
        assert_eq!(read_in(dir.path()).unwrap().as_deref(), Some("1258"));
        kept::remove_private(dir.path(), FILE).unwrap();
        assert_eq!(read_in(dir.path()).unwrap(), None);
    }
}
