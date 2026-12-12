//! The networks the recovery was told to remember, so that it joins one
//! as it starts without a password typed: kept on /metadata beside the
//! settings and the screen lock, root's alone, in plain text as the
//! page that asks for it says. A password kept here is never written
//! to a log; a network's name is, as joining it already logs it.
//!
//! The file is a line a network: its name as the access point sends it
//! and its password, both in hex, so that no name or password needs
//! escaping, how it is protected, as the supplicant names it, and
//! whether it hides its name. The newest is first. Lines written
//! before the hiding was kept have no fourth field and read as a
//! network that does not hide; a reader that old takes the first
//! three fields and leaves the fourth, so the one file serves both.
//!
//! Ported from venti1112/skyward-hummer commit 6abb7df, with the
//! /metadata writing adapted to this fork (see `kept.rs`).

use crate::kept;
use anyhow::Result;
use skyward_net::supplicant::Security;
use std::path::Path;

const FILE: &str = "wifi";

/// A network remembered: its name as the access point sends it, how it
/// is protected, and the password it takes.
#[derive(Clone, PartialEq, Eq)]
pub struct Saved {
    pub ssid: Vec<u8>,
    pub security: Security,
    pub password: String,
    // The name the pages call it, which is the access point's own where
    // it sends one a reader can read.
    pub name: String,
    /// It hides its name, so it is asked for by name: a scan does not
    /// see it, and joining it sets `scan_ssid`.
    pub hidden: bool,
}

/// What is printed of a network kept leaves its password out: a log
/// line or a panic must never carry it.
impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Saved")
            .field("ssid", &self.ssid)
            .field("security", &self.security)
            .field("password", &format_args!("{} characters", self.password.chars().count()))
            .field("name", &self.name)
            .field("hidden", &self.hidden)
            .finish()
    }
}

/// The networks remembered, newest first: none where the file is not
/// there, or holds nothing a reader can take. Failing to read them
/// never blocks the recovery: the WLAN simply joins nothing by itself.
pub fn read() -> Vec<Saved> {
    match kept::with_metadata(|| read_in(Path::new(kept::FOLDER))) {
        Ok(saved) => saved,
        Err(e) => {
            let _ = skyward_sys::kmsg(&format!("the networks remembered were not read: {e:#}"));
            Vec::new()
        }
    }
}

/// Remember `network`, in place of what was remembered of the same
/// name. Called only once the network has joined with that password,
/// so a wrong one is never written down.
pub fn save(network: &Saved) -> Result<Vec<Saved>> {
    kept::with_writable(|| {
        let folder = Path::new(kept::FOLDER);
        let mut saved = read_in(folder)?;
        saved.retain(|s| s.ssid != network.ssid);
        saved.insert(0, network.clone());
        write_in(folder, &saved)?;
        Ok(saved)
    })
}

/// Forget every network remembered: the recovery joins none of them by
/// itself any more.
pub fn forget() -> Result<()> {
    kept::with_writable(|| kept::remove_private(Path::new(kept::FOLDER), FILE))
}

/// Forget the network `ssid`: its password goes with it, so no start
/// joins it by itself, and the others remembered stay. The last one
/// gone, the file goes too.
pub fn forget_network(ssid: &[u8]) -> Result<Vec<Saved>> {
    kept::with_writable(|| forget_in(Path::new(kept::FOLDER), ssid))
}

fn forget_in(folder: &Path, ssid: &[u8]) -> Result<Vec<Saved>> {
    let mut saved = read_in(folder)?;
    saved.retain(|s| s.ssid != ssid);
    if saved.is_empty() {
        kept::remove_private(folder, FILE)?;
    } else {
        write_in(folder, &saved)?;
    }
    Ok(saved)
}

/// What `folder` holds, in the order the file keeps them. A line that
/// does not read is left out, as is a password that is not text: the
/// supplicant is only ever given what the pages could have typed.
fn read_in(folder: &Path) -> Result<Vec<Saved>> {
    let Some(bytes) = kept::read_private(folder, FILE)? else { return Ok(Vec::new()) };
    let text = String::from_utf8_lossy(&bytes);
    let mut saved = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let mut fields = line.split('\t');
        let (Some(ssid), Some(security), Some(password)) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        let hidden = fields.next() == Some("hidden");
        let (Some(ssid), Some(security), Some(password)) = (from_hex(ssid), by_name(security), from_hex(password)) else {
            continue;
        };
        let Ok(password) = String::from_utf8(password) else { continue };
        if ssid.is_empty() || ssid.len() > 32 {
            continue;
        }
        let name = String::from_utf8_lossy(&ssid).into_owned();
        saved.push(Saved { ssid, security, password, name, hidden });
    }
    Ok(saved)
}

fn write_in(folder: &Path, saved: &[Saved]) -> Result<()> {
    let mut text = String::new();
    for network in saved {
        text.push_str(&format!("{}\t{}\t{}\t{}\n", to_hex(&network.ssid), name_of(network.security), to_hex(network.password.as_bytes()), if network.hidden { "hidden" } else { "-" }));
    }
    kept::write_private(folder, FILE, text.as_bytes())
}

/// How the supplicant names the protection `security`.
fn name_of(security: Security) -> &'static str {
    match security {
        Security::Open => "open",
        Security::Owe => "owe",
        Security::Wep => "wep",
        Security::Psk => "psk",
        Security::Sae => "sae",
        Security::PskSae => "psk-sae",
        Security::Enterprise => "enterprise",
    }
}

/// The protection named `name`, where it is one this file knows.
fn by_name(name: &str) -> Option<Security> {
    Some(match name {
        "open" => Security::Open,
        "owe" => Security::Owe,
        "wep" => Security::Wep,
        "psk" => Security::Psk,
        "sae" => Security::Sae,
        "psk-sae" => Security::PskSae,
        "enterprise" => Security::Enterprise,
        _ => return None,
    })
}

/// `bytes` as the pairs of digits the file keeps them in.
fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The bytes `text` names, where every pair is two digits.
fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len()).step_by(2).map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_network_kept_is_read_back_as_it_was_and_the_newest_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        let cafe = Saved { ssid: b"Skyward-Open".to_vec(), name: "Skyward-Open".into(), security: Security::Open, password: String::new(), hidden: false };
        let home = Saved { ssid: b"home".to_vec(), name: "home".into(), security: Security::Psk, password: "secret12".into(), hidden: false };
        write_in(dir.path(), &[home.clone(), cafe.clone()]).unwrap();
        assert_eq!(read_in(dir.path()).unwrap(), [home, cafe]);
    }

    #[test]
    fn a_name_a_password_or_a_protection_that_does_not_read_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let mut text = String::new();
        text.push_str(&format!("{}\tpsk\t{}\n", to_hex(b"good"), to_hex(b"secret12")));
        text.push_str("not hex\tpsk\t\n");
        text.push_str(&format!("{}\tnonsense\t{}\n", to_hex(b"odd"), to_hex(b"x")));
        text.push('\n');
        std::fs::write(dir.path().join(FILE), text).unwrap();
        let saved = read_in(dir.path()).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!((saved[0].name.as_str(), saved[0].security), ("good", Security::Psk));
    }

    #[test]
    fn a_hidden_network_is_kept_as_hidden_and_an_old_line_reads_as_not() {
        let dir = tempfile::tempdir().unwrap();
        let attic = Saved { ssid: b"Attic".to_vec(), name: "Attic".into(), security: Security::Psk, password: "secret12".into(), hidden: true };
        write_in(dir.path(), std::slice::from_ref(&attic)).unwrap();
        assert_eq!(read_in(dir.path()).unwrap(), [attic]);
        // A line from before the fourth field.
        let old = format!("{}\tpsk\t{}\n", to_hex(b"home"), to_hex(b"secret12"));
        std::fs::write(dir.path().join(FILE), old).unwrap();
        let saved = read_in(dir.path()).unwrap();
        assert_eq!((saved[0].name.as_str(), saved[0].hidden), ("home", false));
    }

    #[test]
    fn what_is_printed_of_a_network_kept_leaves_its_password_out() {
        let home = Saved { ssid: b"home".to_vec(), name: "home".into(), security: Security::Psk, password: "secret12".into(), hidden: false };
        let printed = format!("{home:?}");
        assert!(!printed.contains("secret12"), "{printed}");
        assert!(printed.contains("8 characters"), "{printed}");
    }

    #[test]
    fn forgetting_a_network_takes_its_password_and_leaves_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let cafe = Saved { ssid: b"Skyward-Open".to_vec(), name: "Skyward-Open".into(), security: Security::Open, password: String::new(), hidden: false };
        let home = Saved { ssid: b"home".to_vec(), name: "home".into(), security: Security::Psk, password: "secret12".into(), hidden: false };
        write_in(dir.path(), &[home.clone(), cafe.clone()]).unwrap();
        assert_eq!(forget_in(dir.path(), b"home").unwrap().as_slice(), std::slice::from_ref(&cafe), "the other stays");
        assert_eq!(read_in(dir.path()).unwrap().as_slice(), std::slice::from_ref(&cafe));
        assert_eq!(forget_in(dir.path(), b"Skyward-Open").unwrap(), []);
        assert!(!dir.path().join(FILE).exists(), "no networks, no file");
    }
}
