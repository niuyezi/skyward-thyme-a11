//! The decrypt page: where the data partition stands, and the control a
//! user's screen lock is answered with.

use super::*;

/// What work that needs the data partition is told while it is being
/// opened.
pub const DATA_OPENING: Text = texts::toast::DATA_OPENING;

/// What work on the data partition is told once it has been erased whole.
pub const DATA_ERASED: Text = texts::data::ERASED;

/// What work on internal storage is told before the data partition is
/// decrypted.
pub const DECRYPT_FIRST: Text = texts::toast::DECRYPT_FIRST;

/// Which control answers a user's screen lock, by the kind of lock it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keys {
    Pattern,
    Digits,
    Letters,
}

/// Where the data partition stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Data {
    /// Not opened; the decrypt page opens it as it shows.
    #[default]
    Closed,
    /// Being opened as far as it opens with nothing a user knows, which is
    /// also when each user's screen lock is read.
    Opening,
    /// Open, with the owner's own files waiting on their screen lock,
    /// answered with `keys`; `checking` while what they entered is checked.
    /// Another user's own files stay closed: the recovery asks no one but
    /// the owner.
    Locked { user: u32, keys: Keys, checking: bool },
    /// Open, every user's own files with it.
    Open,
    /// Not opened, and why.
    Failed(String),
    /// Erased whole: nothing opens until the system makes it afresh, as it
    /// next starts.
    Erased,
}

impl App {
    /// Whether the opening decrypt page leaves by itself: nothing is asked
    /// for, or the partition cannot be opened. A screen lock can instead be
    /// left unanswered with Not now or Back, so it never traps the user on
    /// this page.
    pub fn opened(&self) -> bool {
        !self.unlock_at_start || matches!(self.state.data, Data::Open | Data::Erased | Data::Failed(_))
    }

    /// Leave the decrypt page for the recovery's other pages, with the data
    /// partition still locked if the user chose not to answer a screen lock.
    /// Work which needs internal storage asks for decryption again; USB
    /// installs, mounts, the terminal and the other pages do not.
    pub(super) fn skip_decrypt(&mut self) {
        self.state.decrypt_after = None;
        self.unlock_at_start = false;
        self.leave(true);
        if self.stack.len() > 1 {
            self.stack.pop();
        } else {
            *self.top_mut() = (Screen::Home, 0.0, Focus::Unset);
        }
        self.settle_page();
        self.refresh();
    }
}

impl Data {
    /// Whether the owner's internal storage can be read: the partition is
    /// open, and so are the owner's own files.
    pub fn storage_open(&self) -> bool {
        matches!(self, Data::Open)
    }
}

impl App {
    /// The data partition is open: every user's own files with it, or
    /// the owner's own files, waiting on their screen lock and answered
    /// with `keys`, still closed.
    pub fn data_waiting(&mut self, waiting: Option<(u32, Keys)>) {
        self.state.data = match waiting {
            Some((user, keys)) => Data::Locked { user, keys, checking: false },
            None => Data::Open,
        };
        self.state.code.clear();
        self.release_start();
        // The page the decrypt page was opened for shows once the
        // owner's files are open; the runtime reads it as it arrives.
        if waiting.is_none()
            && let Some(after) = self.state.decrypt_after.take()
            && self.screen() == Screen::Decrypt
        {
            self.open(after);
        }
        self.refresh();
    }

    /// Let the pages behind the opening decrypt page be used when no screen
    /// lock is left to answer, or the partition cannot be opened and its
    /// failure and retry control must remain reachable.
    fn release_start(&mut self) {
        if self.unlock_at_start && !matches!(self.state.data, Data::Opening | Data::Locked { .. }) {
            self.unlock_at_start = false;
            if self.stack.len() > 1 {
                self.stack.drain(..self.stack.len() - 1);
            }
        }
    }

    /// The screen lock typed is kept, or one kept before is: the switch
    /// that asks for it says so.
    pub fn set_kept(&mut self, kept: bool) {
        self.state.kept_lock = kept;
        self.state.keep_lock = kept;
        self.state.keep_lock_asking = false;
        self.refresh();
    }

    /// The screen lock kept is being tried: the page draws it as checking,
    /// and takes nothing typed meanwhile.
    pub fn lock_checking(&mut self) {
        if let Data::Locked { user, keys, .. } = self.state.data {
            self.state.data = Data::Locked { user, keys, checking: true };
            self.refresh();
        }
    }

    /// The screen lock kept is gone, taken away from the settings or by
    /// turning its switch off: none is asked for at the next start.
    pub fn lock_deleted(&mut self, now: u64) {
        self.state.kept_lock = false;
        self.state.keep_lock = false;
        self.state.keep_lock_asking = false;
        self.refresh();
        let said = self.state.lang.pick(texts::settings::LOCK_DELETED);
        self.say(said, now);
    }

    /// What was kept opened nothing, and is gone: the page asks for it
    /// again, and says why. It is tried once only, never again.
    pub fn lock_forgotten(&mut self, now: u64) {
        self.state.kept_lock = false;
        self.state.keep_lock = false;
        self.state.keep_lock_asking = false;
        if let Data::Locked { checking, .. } = &mut self.state.data {
            *checking = false;
        }
        if self.screen() != Screen::Decrypt {
            self.open(Screen::Decrypt);
        }
        self.refresh();
        let said = self.state.lang.pick(texts::decrypt::LOCK_FORGOTTEN);
        self.say(said, now);
    }

    /// The data partition did not open, and why.
    pub fn data_failed(&mut self, why: String) {
        self.state.data = Data::Failed(why);
        self.release_start();
        self.refresh();
    }

    /// What the user entered did not open their own files: the page asks
    /// again and says why.
    pub fn unlock_failed(&mut self, why: String, now: u64) {
        if let Data::Locked { checking, .. } = &mut self.state.data {
            *checking = false;
        }
        self.refresh();
        self.report(&why, now);
    }

    /// Open the data partition, the decrypt page saying so meanwhile.
    pub(super) fn open_data(&mut self) -> Vec<Effect> {
        self.state.data = Data::Opening;
        self.refresh();
        vec![Effect::OpenData]
    }

    /// Send what was entered at the screen lock of the user whose own
    /// files wait. It is taken as it is sent, so the dots clear while it is
    /// checked, and nothing more is entered until it has been.
    pub(super) fn unlock(&mut self, code: String) -> Vec<Effect> {
        let Data::Locked { user, keys, .. } = self.state.data else { unreachable!("only a screen lock waiting takes what is entered") };
        self.state.data = Data::Locked { user, keys, checking: true };
        self.refresh();
        vec![Effect::Unlock { user, code, keep: self.state.keep_lock }]
    }

    /// Add the dot under the finger to the pattern being drawn.
    pub(super) fn trace(&mut self, t: &Theme, x: f32, y: f32) {
        let Some((cx, cy, span)) = self.frame.as_ref().and_then(|fr| fr.pattern) else { return };
        let reach = t.m.dp(widgets::PATTERN_REACH_DP);
        let dots = widgets::pattern_dots(cx, cy, span);
        if let Some(i) = dots.iter().position(|&(dx, dy)| (dx - x).hypot(dy - y) < reach) {
            self.join(t, i);
        }
    }

    /// Join dot `i` to the pattern being drawn, after the dot it passes
    /// straight over on its way from the last one, as the system's pattern
    /// lock joins that one too. A dot joined once is not joined again.
    pub(super) fn join(&mut self, t: &Theme, i: usize) {
        let drawn = &mut self.state.pattern;
        if drawn.contains(&i) {
            return;
        }
        if let Some(&last) = drawn.last() {
            let (row, col) = ((last / 3) as i32, (last % 3) as i32);
            let (rows, cols) = ((i / 3) as i32 - row, (i % 3) as i32 - col);
            // Two rows or columns away, and not a knight's move.
            let row = if rows.abs() == 2 && cols.abs() != 1 { row + rows.signum() } else { row };
            let col = if cols.abs() == 2 && rows.abs() != 1 { col + cols.signum() } else { col };
            let over = (row * 3 + col) as usize;
            if !drawn.contains(&over) {
                drawn.push(over);
            }
        }
        drawn.push(i);
        self.repaint_pattern(t);
    }

    pub(super) fn repaint_pattern(&mut self, t: &Theme) {
        let Some(fr) = self.frame.as_mut() else { return };
        let Some((cx, cy, span)) = fr.pattern else { return };
        let r = span / 2.0 + t.m.dp(16.0);
        fr.canvas.fill_rect(cx - r, cy - r, r * 2.0, r * 2.0, t.pal.bg);
        widgets::pattern_lock(&mut fr.canvas, t, cx, cy, span, &self.state.pattern);
        self.layer = None;
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::*;

    /// Whether the page shows a key of the keypad or keyboard to tap.
    fn keys_shown(app: &mut App, f: &Fonts, i: &DeviceInfo) -> bool {
        app.frame(f, i).hits.iter().any(|h| matches!(h.action, Action::Type(_)))
    }

    #[test]
    fn the_decrypt_page_opens_the_partition_and_then_asks_with_the_users_own_control() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Home, W, H, PPD);
        assert_eq!(tap(&mut app, &f, &i, Action::Open(Screen::Decrypt)), vec![Effect::OpenData], "no swipe first");
        assert_eq!(app.state.data, Data::Opening);
        assert!(!keys_shown(&mut app, &f, &i) && app.frame(&f, &i).pattern.is_none(), "nothing to answer yet");
        app.data_waiting(Some((0, Keys::Pattern)));
        assert!(app.frame(&f, &i).pattern.is_some(), "the owner set a pattern, so the grid shows");
        app.data_waiting(Some((0, Keys::Digits)));
        assert!(keys_shown(&mut app, &f, &i), "for a code, the keypad");
        app.key(Key::Back, 0);
        assert!(tap(&mut app, &f, &i, Action::Open(Screen::Decrypt)).is_empty(), "open already, it is not opened again");
        let mut first = App::new(Screen::Decrypt, W, H, PPD);
        assert_eq!(first.arrive(), vec![Effect::OpenData], "a recovery that starts on the page opens it as well");
    }

    #[test]
    fn a_recovery_starting_on_decrypt_can_leave_a_lock_unanswered() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Decrypt, W, H, PPD);
        assert_eq!(app.arrive(), vec![Effect::OpenData], "the partition opens as the first page shows");
        assert!(!app.opened());
        app.data_waiting(Some((0, Keys::Digits)));
        assert!(!app.opened(), "a lock is still unanswered, so the page does not leave by itself");
        assert!(app.frame(&f, &i).hits.iter().any(|h| h.action == Action::Skip), "Not now is always shown");
        tap(&mut app, &f, &i, Action::Skip);
        assert_eq!(app.screen(), Screen::Home, "Not now goes to the home page without opening the data");
        assert_eq!(app.state.data, Data::Locked { user: 0, keys: Keys::Digits, checking: false }, "leaving does not pretend to have decrypted");
        assert!(app.act(Action::Open(Screen::Install), 0).is_empty(), "installs are reachable without decrypting");
        assert_eq!(app.screen(), Screen::Install);

        let mut back = App::new(Screen::Decrypt, W, H, PPD);
        back.arrive();
        back.data_waiting(Some((0, Keys::Digits)));
        back.key(Key::Back, 0);
        assert_eq!(back.screen(), Screen::Home, "the back key is the other way out of the opening page");
        assert!(!back.state.data.storage_open());

        let mut unprotected = App::new(Screen::Decrypt, W, H, PPD);
        unprotected.arrive();
        unprotected.data_waiting(None);
        assert!(unprotected.opened(), "no screen lock means nothing to answer");
        let mut failed = App::new(Screen::Decrypt, W, H, PPD);
        failed.arrive();
        failed.data_failed("the key service is not running".into());
        assert!(failed.opened(), "a failure keeps retry and leaving reachable rather than trapping the user");
        assert_eq!(tap(&mut failed, &f, &i, Action::OpenData), vec![Effect::OpenData]);
    }

    #[test]
    fn leaving_the_decrypt_page_goes_back_to_where_it_was_opened_from() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Decrypt, &f, &i);
        tap(&mut app, &f, &i, Action::Skip);
        assert_eq!((app.screen(), app.stack.len()), (Screen::Home, 1), "back on the home page, with no other behind it");
        let mut first = App::new(Screen::Decrypt, W, H, PPD);
        first.arrive();
        first.data_waiting(None);
        tap(&mut first, &f, &i, Action::Skip);
        assert_eq!((first.screen(), first.stack.len()), (Screen::Home, 1), "a recovery that started on the page goes on to the home page");
    }

    #[test]
    fn the_code_typed_on_the_keypad_is_sent_once_and_checked_before_more_is_taken() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Decrypt, W, H, PPD);
        app.data_waiting(Some((0, Keys::Digits)));
        for ch in "1234".chars() {
            tap(&mut app, &f, &i, Action::Type(Cap::Char(ch)));
        }
        assert_eq!(app.state.code, "1234");
        tap(&mut app, &f, &i, Action::Type(Cap::Backspace));
        assert_eq!(app.state.code, "123");
        let fx = tap(&mut app, &f, &i, Action::Type(Cap::Enter));
        assert_eq!(fx, vec![Effect::Unlock { user: 0, code: "123".into(), keep: false }]);
        assert_eq!(app.state.code, "", "what was typed is gone once it is sent");
        assert_eq!(app.state.data, Data::Locked { user: 0, keys: Keys::Digits, checking: true });
        assert!(!keys_shown(&mut app, &f, &i), "nothing more is taken while it is checked");
        app.unlock_failed("the secure world does not recognise that credential".into(), 0);
        assert!(keys_shown(&mut app, &f, &i), "turned down, it is asked for again");
        assert_eq!(app.deadline(0), Some(TOAST_MS), "with why");
        app.data_waiting(None);
        assert_eq!(app.state.data, Data::Open);
    }

    #[test]
    fn nothing_typed_is_not_sent() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Decrypt, W, H, PPD);
        app.data_waiting(Some((0, Keys::Digits)));
        assert!(tap(&mut app, &f, &i, Action::Type(Cap::Enter)).is_empty());
        assert_eq!(app.deadline(0), Some(TOAST_MS), "the page says to type one first");
    }

    #[test]
    fn a_pattern_is_sent_as_the_numbers_of_the_dots_it_joins() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Decrypt, W, H, PPD);
        app.data_waiting(Some((0, Keys::Pattern)));
        let (cx, cy, span) = app.frame(&f, &i).pattern.expect("the grid is on the page");
        let dots = widgets::pattern_dots(cx, cy, span);
        let scroll = app.top().1;
        app.touch(Touch::Down(dots[0].0, dots[0].1 - scroll), &f, 0);
        for &which in &[1usize, 4, 7] {
            app.touch(Touch::Move(dots[which].0, dots[which].1 - scroll), &f, 0);
        }
        let fx = app.touch(Touch::Up, &f, 0);
        assert_eq!(fx, vec![Effect::Unlock { user: 0, code: "1258".into(), keep: false }], "the dots counted from one across the rows");
        assert!(app.state.pattern.is_empty(), "the grid is cleared once it is sent");
        assert!(app.frame(&f, &i).hits.iter().all(|h| h.action != Action::Pattern), "nothing more is drawn while it is checked");
    }

    #[test]
    fn a_pattern_too_short_to_be_one_is_not_sent() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Decrypt, W, H, PPD);
        app.data_waiting(Some((0, Keys::Pattern)));
        let (cx, cy, span) = app.frame(&f, &i).pattern.expect("the grid is on the page");
        let dots = widgets::pattern_dots(cx, cy, span);
        let scroll = app.top().1;
        app.touch(Touch::Down(dots[0].0, dots[0].1 - scroll), &f, 0);
        app.touch(Touch::Move(dots[1].0, dots[1].1 - scroll), &f, 0);
        let fx = app.touch(Touch::Up, &f, 0);
        assert!(fx.is_empty());
        assert_eq!(app.deadline(0), Some(TOAST_MS), "the page says how many dots it takes");
    }

    #[test]
    fn a_partition_that_did_not_open_says_why_and_is_tried_again() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Decrypt, W, H, PPD);
        app.arrive();
        app.data_failed("KeyMint is not running".into());
        assert_eq!(tap(&mut app, &f, &i, Action::OpenData), vec![Effect::OpenData]);
        assert_eq!(app.state.data, Data::Opening);
    }

    #[test]
    fn the_screen_lock_is_kept_only_when_asked_for_twice() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Decrypt, W, H, PPD);
        app.data_waiting(Some((0, Keys::Digits)));
        // Off to begin with, and what is typed is not kept.
        assert!(!app.state.keep_lock, "the switch is not on unless asked for");
        assert_eq!(app.unlock("1234".into()), vec![Effect::Unlock { user: 0, code: "1234".into(), keep: false }]);
        app.data_waiting(Some((0, Keys::Digits)));
        // The first tap only arms the plain-text warning; the second
        // confirms it, and only then is the code kept.
        tap(&mut app, &f, &i, Action::Remember);
        assert!(!app.state.keep_lock && app.state.keep_lock_asking, "one tap does not keep it");
        tap(&mut app, &f, &i, Action::Remember);
        assert!(app.state.keep_lock && !app.state.keep_lock_asking);
        assert_eq!(app.unlock("1234".into()), vec![Effect::Unlock { user: 0, code: "1234".into(), keep: true }]);
    }

    #[test]
    fn turned_off_the_lock_kept_is_taken_away_and_a_wrong_one_is_forgotten() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Decrypt, W, H, PPD);
        app.data_waiting(Some((0, Keys::Digits)));
        app.set_kept(true);
        assert!((app.state.keep_lock, app.state.kept_lock) == (true, true), "a lock is kept, and the switch says so");
        assert_eq!(tap(&mut app, &f, &i, Action::Remember), vec![Effect::ForgetSecret], "off takes the one kept away");
        assert!(!app.state.keep_lock, "the switch is off at once");
        app.set_kept(false);
        assert!(!app.state.kept_lock, "and nothing is kept once it has been taken away");
        // One that opened nothing is taken away too, and the page asks
        // again saying why.
        app.set_kept(true);
        app.data_waiting(Some((0, Keys::Digits)));
        app.state.data = Data::Locked { user: 0, keys: Keys::Digits, checking: true };
        app.lock_forgotten(1000);
        assert!((app.state.keep_lock, app.state.kept_lock) == (false, false));
        assert_eq!(toast(&app), Some("保存的密码不对，已删除"));
    }

    #[test]
    fn the_password_kept_is_deleted_from_the_settings() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Settings, &f, &i);
        app.set_kept(true);
        assert_eq!(tap(&mut app, &f, &i, Action::ForgetKept), vec![Effect::ForgetSecret]);
        app.lock_deleted(0);
        assert!(!app.state.kept_lock);
        assert_eq!(toast(&app), Some("已删除记住的密码"));
        assert!(
            app.frame(&f, &i).hits.iter().any(|h| h.action == Action::ForgetKept),
            "the row stays with nothing to take away"
        );
        assert!(tap(&mut app, &f, &i, Action::ForgetKept).is_empty(), "nothing is taken away");
        assert_eq!(toast(&app), Some("没有记住的密码"));
    }

    #[test]
    fn a_screen_lock_being_checked_takes_nothing_typed() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Decrypt, W, H, PPD);
        app.data_waiting(Some((0, Keys::Digits)));
        app.lock_checking();
        assert!(matches!(app.state.data, Data::Locked { checking: true, .. }));
        assert!(
            !app.frame(&f, &i).hits.iter().any(|h| matches!(h.action, Action::Type(_))),
            "the pad is drawn, and takes nothing, while the kept one is tried"
        );
    }
}
