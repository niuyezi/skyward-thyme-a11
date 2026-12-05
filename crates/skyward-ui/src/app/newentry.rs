//! What the file manager makes: a file or a folder in the folder shown,
//! named and given its permissions as the user types them.

use super::*;

/// What the file manager is making, as its page shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Making {
    /// A folder rather than a file.
    pub folder: bool,
    /// What it is to be called.
    pub name: String,
    /// The permissions it is given, as the three octal digits the page
    /// shows and the keyboard types.
    pub mode: String,
    /// What the keyboard types into.
    pub field: NewField,
}

/// A text field of the page that makes a file or a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewField {
    Name,
    Mode,
}

/// The permissions a new file or folder is given unless the user types
/// others: what everyone may read and write.
pub const NEW_MODE: &str = "666";

/// Why what the page shows was not made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MakeRefused {
    /// Another entry in the folder has the name.
    Taken,
    /// What went wrong, as the system says it.
    Failed(String),
}

impl App {
    /// How making what the page shows went: done, the folder comes back
    /// with the new entry in it; refused, why.
    pub fn made(&mut self, outcome: Result<(), MakeRefused>, now: u64) {
        match outcome {
            Ok(()) => {
                self.state.making = None;
                self.leave(true);
                while matches!(self.screen(), Screen::NewMenu | Screen::NewEntry) {
                    self.stack.pop();
                }
                self.settle_page();
                self.refresh();
                self.say(self.state.lang.pick(texts::toast::MADE), now);
            }
            Err(MakeRefused::Taken) => {
                let name = self.state.making.as_ref().map_or(String::new(), |m| m.name.clone());
                let said = texts::toast::name_taken(self.state.lang, &name);
                self.say(&said, now);
            }
            Err(MakeRefused::Failed(why)) => self.report(&why, now),
        }
    }

    /// The three digits typed as permissions, if they are three octal
    /// digits: the bits they name.
    pub(super) fn mode_typed(&self) -> Option<u32> {
        let m = self.state.making.as_ref().expect("the page makes a file or a folder");
        let digits = m.mode.trim();
        if digits.len() != 3 || !digits.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
            return None;
        }
        u32::from_str_radix(digits, 8).ok()
    }
}
