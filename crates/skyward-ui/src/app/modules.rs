//! The modules page: the root solution the installed system runs, the
//! modules it serves from the data partition, and installing one from a zip
//! without running the script it brings.
//!
//! Ported from venti1112/skyward-hummer commit 3119c43, without its
//! script-running half: there is no switch to run a module's script,
//! because this recovery never does, and the install page says so.

use super::*;

/// What a place is opened to choose: the package the install page installs,
/// or a zip the modules page installs as a module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Wanted {
    #[default]
    Package,
    Module,
}

/// A module being installed from a zip, as its page shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleJob {
    /// Where the zip is, and its path from the top of that place.
    pub place: Place,
    pub path: String,
    /// What that zip is called.
    pub name: String,
    pub stage: ModuleStage,
    /// It is to stop, and is stopping.
    pub stopping: bool,
}

/// Where installing a module stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModuleStage {
    /// The zip is chosen, and waits for the swipe.
    Ready,
    /// The files unpacked so far, of how many the zip holds.
    Unpacking { done: u64, total: u64 },
    Done,
    Stopped,
    Failed(String),
}

impl ModuleStage {
    /// Whether the work is under way.
    pub fn running(&self) -> bool {
        matches!(self, ModuleStage::Unpacking { .. })
    }

    /// Whether it has ended, as it did.
    pub fn ended(&self) -> bool {
        matches!(self, ModuleStage::Done | ModuleStage::Stopped | ModuleStage::Failed(_))
    }
}

impl App {
    /// The root solution and the modules it serves, as the runtime read
    /// them, or why it could not.
    pub fn set_modules(&mut self, store: Result<Store, String>) {
        self.state.modules = Some(store);
        self.refresh();
    }

    /// What was to be done to a module was not done: why.
    pub fn modules_failed(&mut self, why: &str, now: u64) {
        self.refresh();
        self.say(why, now);
    }

    /// A zip was chosen for the modules page, `path` from the top of
    /// `place`: its page opens, and nothing is unpacked until the swipe.
    pub fn module_chosen(&mut self, place: Place, path: String, name: String) {
        let job = ModuleJob { place, path, name, stage: ModuleStage::Ready, stopping: false };
        self.state.module_job = Some(job);
        self.open(Screen::ModuleInstall);
    }

    /// The swipe was made: the runtime unpacks the module from here on, and
    /// the page follows it.
    pub(super) fn module_install_started(&mut self) {
        let Some(job) = self.state.module_job.as_mut() else { return };
        job.stage = ModuleStage::Unpacking { done: 0, total: 0 };
        self.refresh();
    }

    /// The files unpacked so far, of how many the zip holds.
    pub fn module_unpacked(&mut self, done: u64, total: u64) {
        let Some(job) = self.state.module_job.as_mut() else { return };
        if let ModuleStage::Unpacking { .. } = job.stage {
            job.stage = ModuleStage::Unpacking { done, total };
            self.refresh();
        }
    }

    /// Installing the module ended, as `end` says. The runtime reads the
    /// store again, and the page tells how it went meanwhile.
    pub fn module_install_ended(&mut self, end: JobEnd, now: u64) {
        let Some(job) = self.state.module_job.as_mut() else { return };
        job.stopping = false;
        job.stage = match &end {
            JobEnd::Done => ModuleStage::Done,
            JobEnd::Stopped => ModuleStage::Stopped,
            JobEnd::Failed(why) => ModuleStage::Failed(why.clone()),
        };
        let said = match end {
            JobEnd::Failed(why) => Some(why),
            _ => None,
        };
        self.refresh();
        if let Some(why) = said {
            self.say(&why, now);
        }
    }
}

impl State {
    /// Whether the modules are within reach: the data partition is open and
    /// so are the owner's own files. A partition opened as far as it opens
    /// alone — what backing out of the decrypt page leaves — is no door in:
    /// some systems keep /data/adb itself behind the owner's files, and
    /// nothing is listed until they are open.
    pub fn modules_reachable(&self) -> bool {
        self.data.storage_open()
    }

    /// The modules the pages list, as last read.
    pub fn module_list(&self) -> Option<&[Module]> {
        Some(self.modules.as_ref()?.as_ref().ok()?.modules.as_slice())
    }

    /// The module at `at` in that list.
    pub fn module_at(&self, at: usize) -> Option<&Module> {
        self.module_list()?.get(at)
    }
}

impl App {
    /// The module at `at`, to change as the runtime is told to change it:
    /// the switch moves at once, and the read that follows says how it
    /// stands.
    pub(super) fn module_mut(&mut self, at: usize) -> Option<&mut Module> {
        self.state.modules.as_mut()?.as_mut().ok()?.modules.get_mut(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::*;
    use skyward_root::{Installed, Solution};

    fn module(id: &str, name: &str, version: Option<&str>, disabled: bool) -> Module {
        Module {
            id: id.into(),
            name: name.into(),
            version: version.map(str::to_string),
            author: Some("someone".into()),
            size: 1 << 20,
            disabled,
            ..Module::default()
        }
    }

    /// Two modules of Magisk's, one of them left out already.
    fn store() -> Store {
        let installed = Installed { solution: Solution::Magisk, version: Some("27.0".into()), version_code: Some(27000) };
        Store { installed: Some(installed), modules: vec![module("busybox", "Busybox", Some("1.36"), false), module("zram", "Zram", None, true)] }
    }

    /// The modules page, the data partition open and the store read.
    fn page(f: &Fonts, i: &DeviceInfo) -> App {
        let mut app = App::new(Screen::Home, W, H, PPD);
        app.state.data = Data::Open;
        app.refresh();
        tap(&mut app, f, i, Action::Open(Screen::Modules));
        app.set_modules(Ok(store()));
        app
    }

    #[test]
    fn the_home_page_opens_the_modules_once_the_data_partition_is_and_asks_for_them() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Home, W, H, PPD);
        app.state.data = Data::Open;
        app.refresh();
        assert_eq!(tap(&mut app, &f, &i, Action::Open(Screen::Modules)), vec![Effect::ReadModules]);
        assert_eq!(app.screen(), Screen::Modules);
        app.set_modules(Ok(store()));
        assert_eq!(tap(&mut app, &f, &i, Action::ModuleServed(1)), vec![Effect::SetModuleServed { id: "zram".into(), served: true }]);
        assert_eq!(app.screen(), Screen::Modules);
    }

    #[test]
    fn the_modules_ask_for_the_partition_first_and_open_once_it_has() {
        let (f, i) = (fonts(), info());
        // Closed, the row opens the page that opens the partition, which
        // leads on to the modules once it has. Nothing is listed meanwhile.
        let mut app = App::new(Screen::Home, W, H, PPD);
        assert_eq!(tap(&mut app, &f, &i, Action::Open(Screen::Modules)), vec![Effect::OpenData]);
        assert_eq!(app.screen(), Screen::Decrypt);
        assert_eq!(app.state.decrypt_after, Some(Screen::Modules));
        // Back out of it and the page it was to open is not waited on.
        app.key(Key::Back, 0);
        assert_eq!(app.state.decrypt_after, None);
        // Half an open partition is no door in either: the owner's own files
        // are closed, so the row asks for them.
        let mut app = App::new(Screen::Home, W, H, PPD);
        app.data_waiting(Some((0, Keys::Digits)));
        app.refresh();
        assert!(!app.state.modules_reachable());
        tap(&mut app, &f, &i, Action::Open(Screen::Modules));
        assert_eq!(app.screen(), Screen::Decrypt);
        // Unlocked, the page asked for is the one shown, and it reads.
        app.data_waiting(None);
        assert_eq!(app.screen(), Screen::Modules);
        assert_eq!(app.arrive(), vec![Effect::ReadModules]);
    }

    #[test]
    fn the_places_a_zip_is_chosen_from_are_storage_then_a_drive() {
        let (f, i) = (fonts(), info());
        let mut app = page(&f, &i);
        let places: Vec<Place> = app.frame(&f, &i).hits.iter().filter_map(|h| match h.action {
            Action::ModuleFile(place) => Some(place),
            _ => None,
        }).collect();
        assert_eq!(places, [Place::Storage, Place::UsbDrive]);
    }

    #[test]
    fn a_zip_is_picked_only_with_the_owners_own_files_open() {
        let (f, i) = (fonts(), info());
        let mut app = page(&f, &i);
        app.state.data = Data::Locked { user: 0, keys: Keys::Digits, checking: false };
        app.refresh();
        assert!(app.act(Action::ModuleFile(Place::Storage), 0).is_empty());
        assert_eq!(app.screen(), Screen::Decrypt);
    }

    #[test]
    fn no_root_and_no_modules_still_offer_a_zip_to_install() {
        let (f, i) = (fonts(), info());
        let mut app = page(&f, &i);
        app.set_modules(Ok(Store::default()));
        assert!(
            app.frame(&f, &i).hits.iter().any(|h| h.action == Action::ModuleFile(Place::Storage)),
            "installing the first module is offered"
        );
        assert!(
            !app.frame(&f, &i).hits.iter().any(|h| h.action == Action::Confirm(Confirm::DisableModules)),
            "nothing to disable, no swipe to disable it"
        );
    }

    #[test]
    fn a_module_is_served_or_left_out_at_once_and_the_runtime_is_told() {
        let (f, i) = (fonts(), info());
        let mut app = page(&f, &i);
        assert_eq!(tap(&mut app, &f, &i, Action::ModuleServed(0)), vec![Effect::SetModuleServed { id: "busybox".into(), served: false }]);
        app.set_modules(Ok(Store { modules: vec![module("busybox", "Busybox", Some("1.36"), true), module("zram", "Zram", None, true)], ..store() }));
        assert!(app.state.module_at(0).expect("the module").disabled);
        assert_eq!(tap(&mut app, &f, &i, Action::ModuleServed(0)), vec![Effect::SetModuleServed { id: "busybox".into(), served: true }]);
    }

    #[test]
    fn a_module_is_put_off_the_same_way() {
        let (f, i) = (fonts(), info());
        let mut app = page(&f, &i);
        assert_eq!(tap(&mut app, &f, &i, Action::ModuleRemoved(1)), vec![Effect::SetModuleRemoved { id: "zram".into(), removed: true }]);
        assert!(app.state.module_at(1).expect("the module").removing, "the card says so before the runtime does");
    }

    #[test]
    fn every_module_is_left_out_at_once_once_the_swipe_says_so() {
        let (f, i) = (fonts(), info());
        let mut app = page(&f, &i);
        assert_eq!(swipe(&mut app, &f, &i, Confirm::DisableModules), vec![Effect::DisableModules]);
        assert!(app.state.module_list().expect("the modules").iter().all(|m| m.disabled), "the switches move at once");
    }

    #[test]
    fn what_went_wrong_is_said_over_the_page() {
        let (f, i) = (fonts(), info());
        let mut app = page(&f, &i);
        app.modules_failed("read /data/adb/modules: Permission denied", 1000);
        assert_eq!(toast(&app), Some("read /data/adb/modules: Permission denied"));
    }

    /// The page of installing a zip kept under Download.
    fn installing(f: &Fonts, i: &DeviceInfo) -> App {
        let mut app = page(f, i);
        tap(&mut app, f, i, Action::ModuleFile(Place::Storage));
        app.set_place(Place::Storage, String::new(), Ok(vec![entry("Download", folder(2))]), LISTED);
        tap(&mut app, f, i, Action::ChooseEntry(0));
        let zips = vec![entry("zram.zip", FileKind::File), entry("notes.txt", FileKind::File)];
        app.set_place(Place::Storage, "Download".into(), Ok(zips), LISTED);
        tap(&mut app, f, i, Action::ChooseEntry(0));
        app
    }

    #[test]
    fn a_zip_is_chosen_for_a_module_and_opens_the_page_that_installs_it() {
        let (f, i) = (fonts(), info());
        let mut app = page(&f, &i);
        assert_eq!(tap(&mut app, &f, &i, Action::ModuleFile(Place::Storage)), vec![Effect::ReadPlace(Place::Storage, String::new())]);
        assert_eq!((app.screen(), app.state.choosing), (Screen::Choose(Place::Storage), Wanted::Module));
        let zips = vec![entry("zram.zip", FileKind::File)];
        app.set_place(Place::Storage, String::new(), Ok(zips), LISTED);
        assert!(tap(&mut app, &f, &i, Action::ChooseEntry(0)).is_empty(), "nothing is unpacked until the swipe says so");
        assert_eq!(app.screen(), Screen::ModuleInstall);
        let job = app.state.module_job.as_ref().expect("the page shows the zip chosen");
        assert_eq!((job.name.as_str(), &job.stage), ("zram.zip", &ModuleStage::Ready));
    }

    #[test]
    fn a_place_opened_from_the_install_page_chooses_a_package_whatever_was_chosen_last() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Install, W, H, PPD);
        app.state.data = Data::Open;
        app.state.choosing = Wanted::Module;
        app.refresh();
        assert_eq!(
            tap(&mut app, &f, &i, Action::Open(Screen::Choose(Place::Storage))),
            vec![Effect::ReadPlace(Place::Storage, String::new())]
        );
        assert_eq!(app.state.choosing, Wanted::Package, "a package, as the install page installs one");
    }

    #[test]
    fn the_swipe_unpacks_the_module_and_the_page_follows_until_it_has_ended() {
        let (f, i) = (fonts(), info());
        let mut app = installing(&f, &i);
        let install = Effect::InstallModule { place: Place::Storage, path: "Download/zram.zip".into() };
        assert_eq!(swipe(&mut app, &f, &i, Confirm::InstallModule), vec![install]);
        assert!(!app.frame(&f, &i).back, "no going back while it is unpacked");
        app.module_unpacked(3, 10);
        let job = app.state.module_job.as_ref().expect("the page follows it");
        assert_eq!(job.stage, ModuleStage::Unpacking { done: 3, total: 10 });
        app.module_install_ended(JobEnd::Done, 0);
        assert!(app.frame(&f, &i).back, "done, it is the page's to leave");
        assert_eq!(app.state.module_job.as_ref().expect("the page shows how it ended").stage, ModuleStage::Done);
    }

    #[test]
    fn going_back_while_the_module_is_unpacked_stops_it_and_the_page_stays() {
        let (f, i) = (fonts(), info());
        let mut app = installing(&f, &i);
        swipe(&mut app, &f, &i, Confirm::InstallModule);
        assert_eq!(app.key(Key::Back, 1000), vec![Effect::StopModuleInstall]);
        assert_eq!(app.screen(), Screen::ModuleInstall, "the page stays until nothing is left behind");
        assert!(app.state.module_job.as_ref().expect("the page shows the zip").stopping);
        app.module_install_ended(JobEnd::Stopped, 1000);
        assert_eq!(app.state.module_job.as_ref().expect("the page shows how it ended").stage, ModuleStage::Stopped);
    }

    #[test]
    fn a_module_that_could_not_be_installed_says_why_over_its_page() {
        let (f, i) = (fonts(), info());
        let mut app = installing(&f, &i);
        swipe(&mut app, &f, &i, Confirm::InstallModule);
        app.module_install_ended(JobEnd::Failed("the module brings no module.prop".into()), 0);
        assert!(app.frame(&f, &i).back);
        assert_eq!(toast(&app), Some("the module brings no module.prop"));
    }
}
