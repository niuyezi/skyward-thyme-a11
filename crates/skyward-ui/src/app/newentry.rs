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

/// The permissions a new file is given unless the user ticks others:
/// what everyone may read and write. A folder's are the same with
/// running, without which nobody could go into it.
pub const NEW_MODE: u32 = 0o666;
pub const NEW_FOLDER_MODE: u32 = 0o777;

/// Why what the page shows was not made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MakeRefused {
    /// Another entry in the folder has the name.
    Taken,
    /// The folder is on a filesystem shown read only.
    ReadOnly,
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
            Err(MakeRefused::ReadOnly) => {
                let folder = self.state.making.as_ref().is_some_and(|m| m.folder);
                let said = self.state.lang.pick(if folder {
                    texts::toast::NEW_FOLDER_READ_ONLY
                } else {
                    texts::toast::NEW_FILE_READ_ONLY
                });
                self.say(said, now);
            }
            Err(MakeRefused::Failed(why)) => {
                let folder = self.state.making.as_ref().is_some_and(|m| m.folder);
                let said = if folder {
                    texts::toast::new_folder_failed(self.state.lang, &why)
                } else {
                    texts::toast::new_file_failed(self.state.lang, &why)
                };
                self.report(&said, now);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::*;

    #[test]
    fn the_menu_makes_a_file_or_a_folder_once_each_with_their_permissions() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Files, W, H, PPD);
        app.act(Action::OpenNew, 0);
        let hits: Vec<Action> = app.frame(&f, &i).hits.iter().map(|h| h.action).collect();
        assert_eq!(hits.iter().filter(|a| **a == Action::NewFile).count(), 1);
        assert_eq!(hits.iter().filter(|a| **a == Action::NewFolder).count(), 1);
        app.act(Action::NewFile, 0);
        let m = app.state.making.clone().unwrap();
        assert_eq!((m.folder, m.mode), (false, 0o666), "a file everyone may read and write");
        app.act(Action::NewModeBit(0o100), 0);
        assert_eq!(app.state.making.as_ref().unwrap().mode, 0o766, "the permission page ticks bits");
        app.key(Key::Back, 0);
        app.act(Action::NewFolder, 0);
        let m = app.state.making.clone().unwrap();
        assert_eq!((m.folder, m.mode), (true, 0o777), "a folder can be gone into");
    }

    #[test]
    fn a_name_already_there_is_refused_and_read_only_says_which() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Files, W, H, PPD);
        app.state.files.path = "/sdcard".into();
        app.state.files.entries = Ok(vec![entry("notes.txt", FileKind::File)]);
        app.act(Action::OpenNew, 0);
        app.act(Action::NewFile, 0);
        for ch in "notes.txt".chars() {
            app.act(Action::Type(Cap::Char(ch)), 0);
        }
        let fx = app.act(Action::Type(Cap::Enter), 0);
        assert!(fx.is_empty(), "nothing is made over the entry there: {fx:?}");
        assert_eq!(toast(&app), Some("该文件夹中已有\"notes.txt\""));
        app.made(Err(MakeRefused::ReadOnly), 0);
        assert_eq!(toast(&app), Some("此位置为只读，无法新建文件"));
        app.state.making.as_mut().unwrap().folder = true;
        app.made(Err(MakeRefused::ReadOnly), 0);
        assert_eq!(toast(&app), Some("此位置为只读，无法新建文件夹"));
        let _ = app.frame(&f, &i);
    }
}
