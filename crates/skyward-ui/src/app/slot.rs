//! The slot page, and where an update in the slot stands.

use super::*;

impl App {
    /// What the boot control holds of the slots, as the runtime read it, or
    /// why it could not.
    pub fn set_boot_slots(&mut self, slots: Result<BootSlots, String>) {
        self.state.boot_slots = Some(slots);
        self.refresh();
    }

    /// How switching the slot to start next went: what the boot control
    /// holds of the slots now, or why it did not switch.
    pub fn slot_switched(&mut self, outcome: Result<BootSlots, String>, now: u64) {
        match outcome {
            Ok(slots) => {
                self.state.next_slot = None;
                self.state.boot_slots = Some(Ok(slots));
                self.say(&texts::toast::slot_starts_next(self.state.lang, slots.active.letter()), now);
                self.refresh();
            }
            Err(why) => self.say(&texts::toast::switch_failed(self.state.lang, why), now),
        }
    }

    /// Where the update stands, as the runtime read it or a merge has come.
    pub fn set_update(&mut self, standing: Standing) {
        if self.state.update != standing {
            self.state.update = standing;
            self.refresh();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::*;

    #[test]
    fn an_update_waiting_in_the_slot_merges_with_a_swipe_and_shows_how_far_it_has_come() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Advanced, W, H, PPD);
        app.set_update(Standing::Waiting);
        assert_eq!(tap(&mut app, &f, &i, Action::Open(Screen::Update)), vec![Effect::ReadUpdate], "the page reads where the update stands");
        assert_eq!(app.screen(), Screen::Update);
        assert_eq!(swipe(&mut app, &f, &i, Confirm::Merge), vec![Effect::Merge]);
        assert_eq!(app.state.update, Standing::Merging(0.0), "the page turns to the merge at once");
        assert!(app.frame(&f, &i).hits.is_empty(), "nothing to swipe while it merges");
        app.set_update(Standing::Merging(0.5));
        assert!(app.frame(&f, &i).hits.is_empty());
        app.set_update(Standing::Merged);
        assert!(app.frame(&f, &i).hits.is_empty(), "merged, nothing is left to do here");
        app.key(Key::Back, 0);
        assert_eq!(app.screen(), Screen::Advanced);
        app.set_update(Standing::Installed(Slot::A));
        tap(&mut app, &f, &i, Action::Open(Screen::Update));
        assert!(app.frame(&f, &i).hits.is_empty(), "an update in the other slot merges once that slot has started");
    }

    #[test]
    fn the_home_pages_word_on_a_waiting_update_opens_its_page() {
        let (f, mut i) = (fonts(), info());
        i.snapshot = SnapshotState::Snapshotted;
        let mut app = App::new(Screen::Home, W, H, PPD);
        assert_eq!(tap(&mut app, &f, &i, Action::Open(Screen::Update)), vec![Effect::ReadUpdate]);
        assert_eq!(app.screen(), Screen::Update);
    }

    #[test]
    fn the_slot_page_switches_to_the_slot_picked() {
        let (f, i) = (fonts(), DeviceInfo { slot: Some(Slot::B), ..info() });
        let mut app = App::new(Screen::Reboot, W, H, PPD);
        assert_eq!(tap(&mut app, &f, &i, Action::Open(Screen::Slot)), vec![Effect::ReadSlots], "read as the page opens");
        let held = BootSlots { active: Slot::B, bootable: [false, true], successful: [true, true] };
        app.set_boot_slots(Ok(held));
        assert!(swipe(&mut app, &f, &i, Confirm::Slot).is_empty());
        assert_eq!(app.deadline(0), Some(TOAST_MS), "B starts next already");
        tap(&mut app, &f, &i, Action::PickSlot(Slot::A));
        assert_eq!(swipe(&mut app, &f, &i, Confirm::Slot), vec![Effect::SetSlot(Slot::A)]);
        let switched = BootSlots { active: Slot::A, bootable: [true, true], ..held };
        app.slot_switched(Ok(switched), 0);
        assert_eq!((app.state.boot_slots.clone(), app.state.next_slot), (Some(Ok(switched)), None), "the pick is done with");
        tap(&mut app, &f, &i, Action::PickSlot(Slot::B));
        app.key(Key::Back, 0);
        assert_eq!(app.state.next_slot, None, "a pick left unswitched is put down");
    }

    #[test]
    fn the_slot_stays_as_an_update_in_flight_set_it() {
        let (f, i) = (fonts(), DeviceInfo { slot: Some(Slot::B), snapshot: SnapshotState::Snapshotted, ..info() });
        let mut app = App::new(Screen::Slot, W, H, PPD);
        app.set_boot_slots(Ok(BootSlots { active: Slot::A, bootable: [true, true], successful: [false, true] }));
        assert!(app.frame(&f, &i).hits.iter().all(|h| !matches!(h.action, Action::Confirm(_))), "nothing to swipe");
    }
}
