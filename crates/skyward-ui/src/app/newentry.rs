//! What the file manager makes: a file or a folder in the folder shown,
//! named on the keyboard and given its permissions by ticking what each
//! class of user may do with it.

use super::*;

/// What the file manager is making, as its page shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Making {
    /// A folder rather than a file.
    pub folder: bool,
    /// What it is to be called.
    pub name: String,
    /// The permission bits it is given, as the page's switches show them:
    /// read, write and run for the owner, the group and the others, and the
    /// three special bits.
    pub mode: u32,
}

/// The permissions a new file or folder is given unless the user ticks
/// others: what everyone may read and write.
pub const NEW_MODE: u32 = 0o666;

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
}
