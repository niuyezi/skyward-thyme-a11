//! The phone's WLAN inside the recovery, on a thread of its own: the driver
//! brought up, the phone's own wpa_supplicant joining networks, and an
//! address asked for over DHCP and kept. The screen is told how things
//! stand each time that changes.

use crate::wifi::Saved;
use crate::wlan_shield::{errno_name, shield_plan, Shield, ShieldPlan};
use anyhow::{bail, ensure, Context, Result};
use skyward_config::{Firmware, Wlan as Config};
use skyward_net::dhcp::{self, Kept, Lease};
use skyward_net::http::Servers;
use skyward_net::iface;
use skyward_net::reach::{self, Reach};
use skyward_net::sntp::{self, Sought, Time};
use skyward_net::supplicant::{self, Bss, Control, Event as Told, Security};
use skyward_net::wlan::{self, Joined, Link, Next, Power, Stage, Traffic, Wlan};
use skyward_sys::worker::{self, Teller};
use std::fs;
use std::net::Ipv4Addr;
use std::os::fd::RawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The first folder the firmware loader looks in that a recovery can
/// write.
const FIRMWARE: &str = "/etc/firmware";

/// The supplicant's settings, and the folder of its control socket, in the
/// recovery service's own folder.
const HOME: &str = "/skyward/run/supplicant";

/// The user the supplicant takes on as it starts, who has to be able to
/// make its socket.
const WIFI: u32 = 1010;

/// How long the driver may take to make its interface, the chip's firmware
/// loading meanwhile.
const INTERFACE_WAIT: Duration = Duration::from_secs(60);

/// How long the WLAN daemons get to be running, and stay running, before
/// the firmware is started. The supervisor restarts a daemon that ends
/// after a second, so one merely seen running may be on its way out
/// again; it has to still be there after longer than that.
const DAEMON_WAIT: Duration = Duration::from_secs(6);
const DAEMON_STABLE: Duration = Duration::from_secs(2);

/// How long the supplicant may take to open its control socket.
const SOCKET_WAIT: Duration = Duration::from_secs(10);

/// How long the supplicant gets to end once asked to.
const END_WAIT: Duration = Duration::from_secs(3);

/// How often a network joined is read for its signal.
const POLL: Duration = Duration::from_secs(5);

/// How often what went over the interface is counted, for how fast it
/// goes.
const TRAFFIC: Duration = Duration::from_secs(1);

/// How long after the network gave no address it is asked again.
const RETRY: Duration = Duration::from_secs(10);

/// What the screen asks of the WLAN.
pub enum Command {
    On,
    Off,
    Scan,
    Join { ssid: Vec<u8>, name: String, security: Security, password: String, hidden: bool },
    /// Join the kept network `ssid` with the password kept for it.
    JoinSaved { ssid: Vec<u8> },
    Leave,
    /// A network kept just now joins the ones a start may join by itself.
    Remember(Saved),
    /// The kept network `ssid` is forgotten: no start joins it by itself.
    Forget { ssid: Vec<u8> },
    /// Every kept network is forgotten.
    ForgetAll,
}

/// What comes to the thread: a command, how asking for an address went,
/// how far the network joined reaches, or that the screen has let the
/// thread go.
enum Inbox {
    Command(Command),
    Address(u64, Result<Asked>),
    Reach(u64, Reach),
    /// What the SNTP servers answered, asked once a network was found to
    /// reach the internet.
    Time(Result<Time>),
    End,
}

enum Asked {
    Got(Lease),
    Kept(Kept),
}

/// What the thread tells the screen: how the WLAN stands, or how fast data
/// went over it in the last second.
enum Report {
    Wlan(Wlan),
    Traffic(Traffic),
    /// The system clock was set from the network; the pages read it again.
    Clock,
}

pub struct Worker {
    /// What the thread is asked, each of which wakes it.
    inbox: Teller<Inbox>,
    /// What the screen is told. The thread is waited for once it has been
    /// asked to end.
    worker: worker::Worker<Report>,
}

impl Worker {
    /// Start the thread, with the WLAN off. `modules` are the folders the
    /// driver's modules are found in, `libraries` the bundle of the vendor
    /// interface's libraries, and `servers` where the DNS servers the
    /// network gives are kept for whoever looks names up.
    pub fn start(cfg: Config, modules: Vec<PathBuf>, libraries: Option<PathBuf>, servers: Servers, saved: Vec<Saved>, auto_on: bool) -> Result<Worker> {
        let (inbox, asked) = worker::telling().context("make the WLAN thread's inbox")?;
        let back = inbox.clone();
        let worker = worker::Worker::start("wlan", move |tell| {
            let mut s = Station { cfg, modules, libraries, servers, saved, auto_on, left: Vec::new(), state: Wlan::default(), running: None, sought: Sought::default(), back, tell };
            s.run(&asked);
        })?;
        Ok(Worker { inbox, worker })
    }

    pub fn send(&self, c: Command) {
        self.inbox.tell(Inbox::Command(c));
    }

    /// Readable while the screen has something to be told.
    pub fn fd(&self) -> RawFd {
        self.worker.fd()
    }

    /// How the WLAN stands now, and how fast data went over it in the last
    /// second, each if told since the last call.
    pub fn told(&self) -> (Option<Wlan>, Option<Traffic>, bool) {
        let (mut wlan, mut traffic, mut clock_set) = (None, None, false);
        for report in self.worker.events() {
            match report {
                Report::Wlan(w) => wlan = Some(w),
                Report::Traffic(t) => traffic = Some(t),
                Report::Clock => clock_set = true,
            }
        }
        (wlan, traffic, clock_set)
    }
}

impl Drop for Worker {
    /// The WLAN goes off with the thread.
    fn drop(&mut self) {
        self.inbox.tell(Inbox::End);
    }
}

/// The supplicant running, and the address the network gave.
struct Running {
    child: Child,
    control: Control,
    monitor: Control,
    mac: [u8; 6],
    found: Vec<Bss>,
    lease: Option<Held>,
    /// The thread asking for an address or to keep one, and its number;
    /// what an earlier one answers is let go.
    asking: Option<(u64, Arc<AtomicBool>)>,
    asked: u64,
    /// The number of the last look at how far the network reaches; what an
    /// earlier one finds is let go.
    probed: u64,
    /// When to ask for an address again after the network gave none.
    retry_at: Option<Instant>,
    polled_at: Instant,
    /// What had gone over the interface when last counted, while it has an
    /// address.
    counted: Option<Counted>,
}

/// The interface's totals in and out, in bytes, and when they were read.
#[derive(Clone, Copy)]
struct Counted {
    at: Instant,
    rx: u64,
    tx: u64,
}

/// A lease, when it was given, and how far keeping it has come: 0 asks its
/// server at the renewal time, 1 any server at the rebinding time, 2 lets
/// it go when it runs out.
struct Held {
    lease: Lease,
    at: Instant,
    phase: u8,
}

impl Held {
    fn due(&self) -> Instant {
        let after = match self.phase {
            0 => self.lease.renew,
            1 => self.lease.rebind,
            _ => self.lease.seconds,
        };
        self.at + Duration::from_secs(after.into())
    }
}

struct Station {
    cfg: Config,
    modules: Vec<PathBuf>,
    libraries: Option<PathBuf>,
    servers: Servers,
    /// The networks kept, newest first, and whether one of them joins by
    /// itself as the WLAN comes up. `auto` is that joining still to do
    /// in this bringing-up: it is tried once, on the first scan that
    /// sees a kept network, and only behind the socket folder's memory
    /// cover (see `join_saved`).
    saved: Vec<Saved>,
    auto_on: bool,
    /// The networks the user left, or whose kept password was refused, in
    /// this run: they are not joined by themselves until it starts anew.
    left: Vec<Vec<u8>>,
    state: Wlan,
    running: Option<Running>,
    /// Whether the system clock has been set from the network since the
    /// recovery started; a network found to reach the internet is asked
    /// the time once, and a failure is retried only on a later network.
    sought: Sought,
    /// What a thread asking for an address, or looking how far the
    /// network reaches, answers to: the thread's own inbox.
    back: Teller<Inbox>,
    tell: Teller<Report>,
}

impl Station {
    fn run(&mut self, asked: &worker::Told<Inbox>) {
        let mut told = self.state.clone();
        loop {
            let mut fds = vec![libc::pollfd { fd: asked.fd(), events: libc::POLLIN, revents: 0 }];
            if let Some(r) = &self.running {
                fds.push(libc::pollfd { fd: r.monitor.fd(), events: libc::POLLIN, revents: 0 });
            }
            let timeout = self.next().map_or(-1, |at| at.saturating_duration_since(Instant::now()).as_millis().min(60_000) as i32);
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) } < 0 {
                let e = std::io::Error::last_os_error();
                assert_eq!(e.kind(), std::io::ErrorKind::Interrupted, "poll the WLAN thread's inputs: {e}");
            }
            for message in asked.take() {
                match message {
                    Inbox::Command(c) => self.command(c),
                    Inbox::Address(n, answer) => self.addressed(n, answer),
                    Inbox::Reach(n, reach) => self.reached(n, reach),
                    Inbox::Time(answer) => self.timed(answer),
                    Inbox::End => return self.off(),
                }
            }
            self.listen();
            self.timers();
            if self.state != told {
                told = self.state.clone();
                self.tell.tell(Report::Wlan(told.clone()));
            }
        }
    }

    /// The soonest a timer is due.
    fn next(&self) -> Option<Instant> {
        let r = self.running.as_ref()?;
        let poll = matches!(self.state.joined, Some(Joined { stage: Stage::Connected(_), .. })).then(|| r.polled_at + POLL);
        let count = r.lease.as_ref().map(|_| r.counted.map_or_else(Instant::now, |c| c.at + TRAFFIC));
        [r.lease.as_ref().filter(|_| r.asking.is_none()).map(Held::due), r.retry_at, poll, count].into_iter().flatten().min()
    }

    fn command(&mut self, c: Command) {
        match c {
            Command::On => self.on(),
            Command::Off => self.off(),
            Command::Scan => {
                let named: Vec<Vec<u8>> = self.saved.iter().filter(|s| s.hidden).map(|s| s.ssid.clone()).collect();
                let scan = supplicant::scan_command(&named);
                if let Some(r) = &self.running {
                    // A scan under way answers FAIL-BUSY, and its results
                    // come all the same.
                    if let Err(e) = r.control.ask(&scan) {
                        self.lost(e);
                    }
                }
            }
            Command::JoinSaved { ssid } => {
                // The password kept never reaches the pages; joining
                // again is asked for by name alone.
                self.left.retain(|s| s != &ssid);
                match self.saved.iter().find(|s| s.ssid == ssid).cloned() {
                    Some(network) => self.command(Command::Join {
                        ssid: network.ssid,
                        name: network.name,
                        security: network.security,
                        password: network.password,
                        hidden: network.hidden,
                    }),
                    None => {
                        let _ = skyward_sys::kmsg("a network asked to join again is not kept any more");
                    }
                }
            }
            Command::Join { ssid, name, security, password, hidden } => {
                self.left.retain(|s| s != &ssid);
                self.unaddress();
                let mut joined = Joined { ssid, name, security, stage: Stage::Joining };
                if let Err(e) = self.join(&joined, &password, hidden) {
                    let _ = skyward_sys::kmsg(&format!("joining {} failed: {e:#}", joined.name));
                    joined.stage = Stage::Failed;
                }
                self.state.joined = Some(joined);
            }
            Command::Leave => {
                if let Some(j) = &self.state.joined
                    && !self.left.contains(&j.ssid)
                {
                    self.left.push(j.ssid.clone());
                }
                self.unaddress();
                if let Some(r) = &self.running
                    && let Err(e) = r.control.order("REMOVE_NETWORK all")
                {
                    self.lost(e);
                }
                self.state.joined = None;
            }
            Command::Remember(network) => {
                self.saved.retain(|s| s.ssid != network.ssid);
                self.saved.insert(0, network);
            }
            Command::Forget { ssid } => self.saved.retain(|s| s.ssid != ssid),
            Command::ForgetAll => self.saved.clear(),
        }
    }

    fn on(&mut self) {
        if self.running.is_some() {
            return;
        }
        self.state.power = Power::Starting;
        self.tell.tell(Report::Wlan(self.state.clone()));
        match self.start() {
            Ok(r) => {
                self.running = Some(r);
                self.state.power = Power::On;
                self.command(Command::Scan);
            }
            Err(e) => {
                let _ = skyward_sys::kmsg(&format!("the WLAN did not come up: {e:#}"));
                self.state.power = Power::Failed(format!("{e:#}"));
            }
        }
    }

    fn start(&self) -> Result<Running> {
        bring_up(&self.cfg, &self.modules)?;
        let (mut child, socket) = start_supplicant(&self.cfg, self.libraries.as_deref())?;
        // The socket's directory entry can appear before the supplicant has
        // bound it. Connecting at that instant fails even though the radio
        // is coming up normally, so wait for the control interface itself.
        let connected = (|| -> Result<(Control, Control)> {
            let until = Instant::now() + SOCKET_WAIT;
            loop {
                if let Some(status) = child.try_wait().context("look at wpa_supplicant")? {
                    bail!("wpa_supplicant ended as it started: {status}");
                }
                match Control::open(&socket) {
                    Ok(control) => {
                        ensure!(control.ask("PING")?.trim_end() == "PONG", "wpa_supplicant does not answer PING");
                        let monitor = Control::open(&socket)?;
                        monitor.attach()?;
                        return Ok((control, monitor));
                    }
                    Err(e) if Instant::now() < until => {
                        let _ = e;
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(e) => return Err(e),
                }
            }
        })();
        let (control, monitor) = match connected {
            Ok(both) => both,
            Err(e) => {
                end(&mut child, None);
                return Err(e);
            }
        };
        let mac = iface::hardware_address(&self.cfg.interface)?;
        Ok(Running {
            child,
            control,
            monitor,
            mac,
            found: Vec::new(),
            lease: None,
            asking: None,
            asked: 0,
            probed: 0,
            retry_at: None,
            polled_at: Instant::now(),
            counted: None,
        })
    }

    fn off(&mut self) {
        self.unaddress();
        if let Some(mut r) = self.running.take() {
            end(&mut r.child, Some(&r.control));
        }
        if let Err(e) = iface::set_up(&self.cfg.interface, false) {
            let _ = skyward_sys::kmsg(&format!("{e:#}"));
        }
        self.state = Wlan::default();
    }

    /// The supplicant no longer answers: the WLAN is off, and why is said.
    fn lost(&mut self, e: anyhow::Error) {
        let _ = skyward_sys::kmsg(&format!("the WLAN went away: {e:#}"));
        self.off();
        self.state.power = Power::Failed(format!("{e:#}"));
    }

    fn join(&self, joined: &Joined, password: &str, hidden: bool) -> Result<()> {
        let r = self.running.as_ref().context("the WLAN is off")?;
        r.control.order("REMOVE_NETWORK all")?;
        let id: u32 = r.control.ask("ADD_NETWORK")?.trim().parse().context("wpa_supplicant numbered the network with no number")?;
        // One the last scan did not see may hide its name, as one added by
        // hand may; one told to hide is asked for by name either way.
        let hidden = hidden || !r.found.iter().any(|b| b.ssid == joined.ssid);
        for c in supplicant::network_commands(id, &joined.ssid, joined.security, password, hidden)? {
            r.control.order(&c)?;
        }
        r.control.order(&format!("SELECT_NETWORK {id}"))
    }

    /// Read what the supplicant has told.
    fn listen(&mut self) {
        let Some(r) = &self.running else { return };
        let messages = match r.monitor.messages() {
            Ok(m) => m,
            Err(e) => return self.lost(e),
        };
        for m in messages {
            let Some(told) = supplicant::event(&m) else { continue };
            match told {
                Told::ScanResults => {
                    if let Err(e) = self.read_scan() {
                        return self.lost(e);
                    }
                }
                Told::ScanFailed => {}
                Told::Terminating => return self.lost(anyhow::anyhow!("wpa_supplicant ended")),
                other => self.joining(&other),
            }
        }
    }

    fn read_scan(&mut self) -> Result<()> {
        let r = self.running.as_mut().expect("scan results come from a supplicant running");
        let mut found = Vec::new();
        let mut first = 0;
        loop {
            let page = supplicant::bss_list(&r.control.ask(&supplicant::bss_command(first))?)?;
            let Some(last) = page.last() else { break };
            first = last.id + 1;
            found.extend(page);
        }
        self.state.networks = wlan::networks(&found);
        r.found = found;
        self.join_saved();
        Ok(())
    }

    /// Join the strongest kept network this scan saw, once, where
    /// joining at startup stands on. The socket folder's memory cover
    /// is checked first and fails closed, as bringing the WLAN up
    /// does: where the folder cannot be hidden, nothing joins by
    /// itself, and the phone's own folder is never written in. A scan
    /// that sees no kept network leaves the joining for a later one.
    /// The password is never written to a log.
    fn join_saved(&mut self) {
        if !self.auto_on || self.saved.is_empty() || self.state.power != Power::On {
            return;
        }
        // A network joined or being joined is not replaced: a scan that
        // finds another kept one waits until the supplicant gives the
        // current one up.
        if self.state.joined.as_ref().is_some_and(|j| !matches!(j.stage, Stage::Failed | Stage::NotFound)) {
            return;
        }
        let Some(r) = &self.running else { return };
        let mut best: Option<(&Saved, i32)> = None;
        for network in &self.saved {
            if self.left.contains(&network.ssid) {
                continue;
            }
            if let Some(signal) = r.found.iter().filter(|b| b.ssid == network.ssid).map(|b| b.signal).max()
                && best.is_none_or(|(_, s)| signal > s)
            {
                best = Some((network, signal));
            }
        }
        // A kept network that hides its name answers only a scan that
        // names it; where no scan saw a kept one, the newest hiding one
        // not left is asked for by name, as upstream does.
        let best = match best {
            Some((network, _)) => Some(network),
            None => self.saved.iter().find(|network| network.hidden && !self.left.contains(&network.ssid)),
        };
        let Some(network) = best else { return };
        let network = network.clone();
        if let Err(e) = hide_sockets_folder() {
            let _ = skyward_sys::kmsg(&format!("no kept network joins by itself: the WLAN socket folder is not hidden: {e:#}"));
            return;
        }
        let _ = skyward_sys::kmsg(&format!("joining the kept network {} by itself", network.name));
        self.command(Command::Join { ssid: network.ssid, name: network.name, security: network.security, password: network.password, hidden: network.hidden });
    }

    fn joining(&mut self, told: &Told) {
        let Some(j) = &mut self.state.joined else { return };
        let ssid = j.ssid.clone();
        match j.on(told) {
            Next::Show => {}
            Next::Address => self.ask_address(),
            Next::Unaddress => self.unaddress(),
            Next::Forget => {
                if !self.left.contains(&ssid) {
                    self.left.push(ssid);
                }
                if let Some(r) = &self.running
                    && let Err(e) = r.control.order("REMOVE_NETWORK all")
                {
                    self.lost(e);
                }
            }
        }
    }

    /// Ask the network for an address, on a thread of its own.
    fn ask_address(&mut self) {
        let interface = self.cfg.interface.clone();
        let back = self.back.clone();
        let Some(r) = &mut self.running else { return };
        r.retry_at = None;
        if let Some((_, stop)) = r.asking.take() {
            stop.store(true, Ordering::Relaxed);
        }
        r.asked += 1;
        let n = r.asked;
        let stop = Arc::new(AtomicBool::new(false));
        r.asking = Some((n, stop.clone()));
        let mac = r.mac;
        let keeping = r.lease.as_ref().map(|h| (h.lease.clone(), h.phase));
        thread::spawn(move || {
            let answer = match keeping {
                None => dhcp::obtain(&interface, mac, &stop).map(Asked::Got),
                Some((lease, phase)) => dhcp::keep(&interface, mac, &lease, phase > 0, &stop).map(Asked::Kept),
            };
            back.tell(Inbox::Address(n, answer));
        });
    }

    fn addressed(&mut self, n: u64, answer: Result<Asked>) {
        let Some(r) = &mut self.running else { return };
        if r.asking.as_ref().map(|(m, _)| *m) != Some(n) {
            return;
        }
        r.asking = None;
        let lease = match answer {
            Ok(Asked::Got(lease)) | Ok(Asked::Kept(Kept::Kept(lease))) => lease,
            Ok(Asked::Kept(Kept::Unanswered)) => {
                if let Some(h) = &mut r.lease {
                    h.phase += 1;
                }
                return;
            }
            Ok(Asked::Kept(Kept::Refused)) => {
                self.unaddress();
                return self.ask_address();
            }
            Err(e) if e.is::<skyward_net::Stopped>() => return,
            Err(e) => {
                let _ = skyward_sys::kmsg(&format!("no address: {e:#}"));
                r.retry_at = Some(Instant::now() + RETRY);
                if let Some(j) = &mut self.state.joined {
                    j.stage = Stage::NoAddress(format!("{e:#}"));
                }
                return;
            }
        };
        let same = r.lease.as_ref().is_some_and(|h| (h.lease.address, h.lease.mask, h.lease.router) == (lease.address, lease.mask, lease.router));
        if !same
            && let Err(e) = iface::configure(&self.cfg.interface, lease.address, lease.mask, lease.router)
        {
            let _ = skyward_sys::kmsg(&format!("{e:#}"));
            r.retry_at = Some(Instant::now() + RETRY);
            if let Some(j) = &mut self.state.joined {
                j.stage = Stage::NoAddress(format!("{e:#}"));
            }
            return;
        }
        let _ = skyward_sys::kmsg(&format!(
            "{} has {} ({}) through {:?} for {} s, kept again after {} s",
            self.cfg.interface, lease.address, lease.mask, lease.router, lease.seconds, lease.renew
        ));
        *self.servers.lock().expect("the DNS servers are not held by a thread that panicked") = lease.dns.clone();
        let mut link = Link::new(&lease, r.mac);
        // An address kept keeps how far its network was found to reach; a
        // new one has it looked at.
        link.reach = match &self.state.joined {
            Some(Joined { stage: Stage::Connected(had), .. }) if same => had.reach.clone(),
            _ => None,
        };
        let look = link.reach.is_none().then(|| lease.dns.clone());
        r.lease = Some(Held { lease, at: Instant::now(), phase: 0 });
        if let Some(j) = &mut self.state.joined {
            j.stage = Stage::Connected(link);
        }
        if let Some(dns) = look {
            self.probe(dns);
        }
        self.poll_link();
    }

    /// Look how far the network joined reaches, on a thread of its own, the
    /// page's name looked up in the network's own DNS servers, `dns`.
    fn probe(&mut self, dns: Vec<Ipv4Addr>) {
        let (page, back) = (self.cfg.probe.clone(), self.back.clone());
        let Some(r) = &mut self.running else { return };
        r.probed += 1;
        let n = r.probed;
        thread::spawn(move || {
            let reach = reach::probe(&page, &dns);
            back.tell(Inbox::Reach(n, reach));
        });
    }

    fn reached(&mut self, n: u64, reach: Reach) {
        if self.running.as_ref().is_none_or(|r| r.probed != n) {
            return;
        }
        let Some(Joined { stage: Stage::Connected(link), .. }) = &mut self.state.joined else { return };
        let _ = skyward_sys::kmsg(&format!("the network on {} {reach}", self.cfg.interface));
        let online = reach == Reach::Online;
        link.reach = Some(reach);
        if online {
            self.ask_time();
        }
    }

    /// Whether the network joined was found to reach the internet.
    fn online(&self) -> bool {
        matches!(&self.state.joined, Some(Joined { stage: Stage::Connected(link), .. }) if link.reach == Some(Reach::Online))
    }

    /// The network joined reaches the internet: unless the system clock
    /// was set from it already, or the servers are being asked, ask them
    /// the time on a thread of its own, their names looked up in the
    /// network's own DNS servers. Failure is silent but for the log.
    fn ask_time(&mut self) {
        let Some(dns) = self.running.as_ref().and_then(|r| r.lease.as_ref()).map(|h| h.lease.dns.clone()) else { return };
        if !self.sought.online() {
            return;
        }
        let back = self.back.clone();
        thread::spawn(move || back.tell(Inbox::Time(sntp::query(&dns))));
    }

    /// The servers gave the time, which the system clock alone is set to
    /// (not the RTC, not persist), or gave none: they are asked again
    /// when a network is next found to reach the internet.
    fn timed(&mut self, answer: Result<Time>) {
        let set = answer.and_then(|time| {
            let stood = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            let now = time.now();
            skyward_sys::clock::set(now)?;
            Ok(format!("clock set to {} ms, as {} at stratum {} gave it; it stood at {} ms", now.as_millis(), time.server, time.stratum, stood.as_millis()))
        });
        match set {
            Ok(done) => {
                let _ = skyward_sys::kmsg(&done);
                self.sought.set();
                self.tell.tell(Report::Clock);
            }
            Err(e) => {
                let _ = skyward_sys::kmsg(&format!("clock not set from the network: {e:#}"));
                if self.sought.failed() && self.online() {
                    self.ask_time();
                }
            }
        }
    }

    /// Give the address back, and stop asking for one or keeping it.
    fn unaddress(&mut self) {
        let Some(r) = &mut self.running else { return };
        r.retry_at = None;
        if let Some((_, stop)) = r.asking.take() {
            stop.store(true, Ordering::Relaxed);
        }
        if r.lease.take().is_some()
            && let Err(e) = iface::unconfigure(&self.cfg.interface)
        {
            let _ = skyward_sys::kmsg(&format!("{e:#}"));
        }
        // Nothing goes over a network left, and counting starts afresh on
        // the next one.
        if r.counted.take().is_some() {
            self.tell.tell(Report::Traffic(Traffic::default()));
        }
        self.servers.lock().expect("the DNS servers are not held by a thread that panicked").clear();
    }

    fn timers(&mut self) {
        let now = Instant::now();
        let Some(r) = &mut self.running else { return };
        if r.retry_at.is_some_and(|at| now >= at) {
            r.retry_at = None;
            return self.ask_address();
        }
        if r.asking.is_none()
            && let Some(h) = &r.lease
            && now >= h.due()
        {
            if h.phase >= 2 {
                // The lease ran out with no server to keep it.
                self.unaddress();
                if let Some(j) = &mut self.state.joined {
                    j.stage = Stage::Addressing;
                }
            }
            return self.ask_address();
        }
        if now >= r.polled_at + POLL {
            self.poll_link();
        }
        if let Some(r) = &self.running
            && r.lease.is_some()
            && r.counted.is_none_or(|c| now >= c.at + TRAFFIC)
        {
            self.count(now);
        }
    }

    /// Read what has gone over the interface, and tell how fast it went
    /// since the last reading.
    fn count(&mut self, now: Instant) {
        let stats = Path::new("/sys/class/net").join(&self.cfg.interface).join("statistics");
        let read = |name: &str| -> Result<u64> {
            let path = stats.join(name);
            let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
            text.trim().parse().with_context(|| format!("{} holds no count", path.display()))
        };
        let (rx, tx) = match (read("rx_bytes"), read("tx_bytes")) {
            (Ok(rx), Ok(tx)) => (rx, tx),
            (Err(e), _) | (_, Err(e)) => return self.lost(e),
        };
        let Some(r) = &mut self.running else { return };
        if let Some(c) = r.counted {
            let secs = now.duration_since(c.at).as_secs_f64();
            let rate = |total: u64, before: u64| (total.saturating_sub(before) as f64 / secs).round() as u64;
            self.tell.tell(Report::Traffic(Traffic { rx: rate(rx, c.rx), tx: rate(tx, c.tx) }));
        }
        r.counted = Some(Counted { at: now, rx, tx });
    }

    /// Read the network joined for its signal and speed.
    fn poll_link(&mut self) {
        let Some(r) = &mut self.running else { return };
        r.polled_at = Instant::now();
        let Some(Joined { stage: Stage::Connected(link), .. }) = &mut self.state.joined else { return };
        // A plain STATUS has Android's supplicant tell every listener again
        // that the network is connected; this one leaves that out.
        let (signal, status) = match (r.control.ask("SIGNAL_POLL"), r.control.ask("STATUS-NO_EVENTS")) {
            (Ok(signal), Ok(status)) => (signal, status),
            (Err(e), _) | (_, Err(e)) => return self.lost(e),
        };
        let fields = supplicant::fields(&signal);
        if let Some(rssi) = fields.get("RSSI").and_then(|v| v.parse().ok()) {
            link.signal = rssi;
        }
        if let Some(f) = fields.get("FREQUENCY").and_then(|v| v.parse().ok()) {
            link.frequency = f;
        }
        link.speed = fields.get("LINKSPEED").and_then(|v| v.parse().ok());
        link.generation = supplicant::fields(&status).get("wifi_generation").and_then(|v| v.parse().ok());
    }
}

/// Hide the folders the phone's WLAN daemons keep their own sockets in,
/// under the data partition. Those folders are the phone's own, and a file
/// a recovery leaves in them is one the phone's daemons cannot use after it
/// starts — the supplicant of the installed system cannot bind its socket,
/// so the phone has no WLAN until the partition is wiped. Where the
/// partition is mounted, the folder is therefore hidden behind a memory
/// one for as long as this recovery runs, and nothing written there
/// outlives it. A partition not mounted yet has the empty folder it will
/// be mounted on, and the places are made there, hidden once it is mounted
/// over them.
///
/// This fails closed. A state that cannot be read, a memory folder that
/// cannot be mounted or cannot be seen to have taken, and a mounted
/// partition with no folder of its own are all errors, and the caller
/// does not bring the WLAN up: nothing here creates, owns, or modes a
/// folder on the phone's own partition, ever. Which of those it is, is
/// decided by [`shield_plan`], where the decision is tested.
fn hide_sockets_folder() -> Result<Shield> {
    const FOLDER: &str = "/data/vendor/wifi";
    let at = Path::new(FOLDER);
    let data = Path::new("/data");
    // A fact that cannot be read is not taken for the convenient answer:
    // whether the partition is mounted is what tells the phone's own
    // folder from the placeholder, so not knowing stops here.
    let data_mounted = skyward_block::mount::is_mount_point(data)
        .context("tell whether the data partition is mounted, so the WLAN socket folder is not touched")?;
    let folder = match fs::symlink_metadata(at) {
        Ok(m) => Some(m.is_dir()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("look at {FOLDER}")),
    };
    let mounted_on = skyward_block::mount::visible(at)
        .with_context(|| format!("tell what is mounted on {FOLDER}, so it is not touched"))?
        .map(|v| v.filesystem);
    match shield_plan(data_mounted, folder, mounted_on.as_deref()) {
        ShieldPlan::Already(shield) => Ok(shield),
        ShieldPlan::Refuse(why) => bail!("{why} ({FOLDER}); the WLAN is not brought up"),
        ShieldPlan::MakePlaceholder => {
            fs::create_dir_all(at).with_context(|| format!("make the placeholder {FOLDER}"))?;
            // The partition mounting over the placeholder between the
            // check above and the making would make what was just made
            // the phone's own. It is not written in then: the check is
            // made again, and the socket places are not placed.
            ensure!(
                !skyward_block::mount::is_mount_point(data)
                    .context("tell whether the data partition mounted over the WLAN socket folder's placeholder")?,
                "the data partition mounted while {FOLDER}'s placeholder was made; the WLAN is not brought up"
            );
            Ok(Shield::Placeholder)
        }
        ShieldPlan::MountMemory => {
            let options = ["mode=0770".to_string(), format!("uid={WIFI}"), format!("gid={WIFI}")];
            skyward_block::mount::mount(Path::new("tmpfs"), at, "tmpfs", &options)
                .with_context(|| format!("hide {FOLDER} behind a memory folder; the WLAN is not brought up"))?;
            // Mounted is not taken for hidden until the mount table says
            // a memory folder is what shows there.
            let showing = skyward_block::mount::visible(at)
                .with_context(|| format!("tell what is mounted on {FOLDER} after hiding it"))?
                .map(|v| v.filesystem);
            ensure!(
                showing.as_deref() == Some("tmpfs"),
                "{FOLDER} was hidden behind a memory folder, but {:?} shows there; the WLAN is not brought up",
                showing.as_deref().unwrap_or("nothing")
            );
            skyward_sys::kmsg(&format!("{FOLDER} is hidden behind a memory folder for this run"))?;
            Ok(Shield::Hidden)
        }
    }
}

/// Cover the folders the WLAN daemon writes under the data partition with a
/// memory one, once that partition is mounted: a start before it was mounted
/// wrote to the empty folder it is mounted over, and a start after it must not
/// write to the phone's own. How the folder stands is given back, and an
/// error means it is not hidden and must not be written in. The socket
/// places are made again inside the memory folder that is now what shows
/// there: the ones the start made before the partition was mounted sat in
/// the placeholder the mount covered, and the daemon cannot bind its user
/// socket without them — it ends as soon as it starts, with status 0 and
/// nothing said (thyme, 2026-12-19).
pub fn shield_data_folder() -> Result<Shield> {
    let shield = hide_sockets_folder()?;
    place_sockets(shield)?;
    Ok(shield)
}

/// Make the places inside that folder, for the sockets themselves. This is
/// only ever called with the folder hidden — behind a memory folder, or
/// the placeholder of a partition not mounted yet — which the `shield`
/// it is handed is the proof of: there is no way to call it on the phone's
/// own folder. A place that cannot be made stops the WLAN coming up,
/// rather than leaving the daemon to give up on it once a second.
fn place_sockets(shield: Shield) -> Result<()> {
    let _ = skyward_sys::kmsg(&format!("the WLAN socket places are made where the folder is {}", shield.said()));
    let known = skyward_sys::ueventd::accounts(
        &skyward_sys::ueventd::PASSWD_FILES.iter().chain(&skyward_sys::ueventd::GROUP_FILES).copied().collect::<Vec<_>>(),
    );
    let owner = known.get("system").copied();
    if owner.is_none() {
        let _ = skyward_sys::kmsg("no system account is known, so the WLAN socket places keep the owner they are made with");
    }
    // The folders the sockets sit in are the daemon's own user's too: the
    // daemon binds /data/vendor/wifi/sockets/cnss_user_server as `system`
    // and has to walk the folders above it to get there. Made by
    // `create_dir_all` those parents are root's and closed (0700), and
    // the bind got EACCES, the daemon ending with status 0 once a second
    // (thyme, 2026-12-22, data partition closed so the folder was the
    // placeholder). Both shields keep these two parents in memory or on
    // the placeholder, never on the phone's own partition.
    for folder in [
        "/data/vendor/wifi",
        "/data/vendor/wifi/wpa",
        "/data/vendor/wifi/sockets",
        "/data/vendor/wifi/wpa/sockets",
    ] {
        let path = Path::new(folder);
        fs::create_dir_all(path).with_context(|| format!("make {folder} for the WLAN sockets"))?;
        if let Some(id) = owner {
            std::os::unix::fs::chown(path, Some(id), Some(id))
                .with_context(|| format!("give {folder} to the WLAN sockets' own user"))?;
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o770))
            .with_context(|| format!("keep {folder} to the WLAN sockets' own user"))?;
        let _ = skyward_sys::kmsg(&format!("made {folder} for the WLAN sockets"));
    }
    Ok(())
}

/// Load the driver where its interface is not there yet, and bring the
/// interface up.
fn bring_up(cfg: &Config, modules: &[PathBuf]) -> Result<()> {
    let net = Path::new("/sys/class/net").join(&cfg.interface);
    if !net.exists() {
        // The phone's WLAN daemon keeps its own sockets under the data
        // partition, and a recovery that has not opened that partition has
        // no folder for them to be made in: the daemon then gives up with
        // nothing but "no such file or directory", once a second, and the
        // interface never appears. Make the place it binds, as the phone's
        // own start finds it already made — and, where the partition is
        // mounted, behind a memory folder, so what is written there is not
        // left in the phone's own.
        // Failing to hide the folder fails the whole bring-up: the
        // socket places are made only where the folder is hidden, and a
        // WLAN that does not come up in the recovery is recoverable in a
        // way a phone whose own folder was written in is not.
        let shield = hide_sockets_folder()?;
        place_sockets(shield)?;
        log_platform();
        // The module talks to a platform driver the phone's own start brings
        // up before it; loaded where that driver has no device, this phone's
        // WLAN module takes the kernel down rather than failing to load, so
        // it is not loaded at all.
        ensure!(platform_ready(), "the phone has no WLAN platform device, so its module is not loaded");
        // The firmware is not started unless the daemons it answers
        // through are up, and that is settled before the module is loaded:
        // the driver's own probe starts the firmware and its wait for the
        // ready indication, and where the CNSS daemon is not running to
        // answer it, the platform driver then asks the subsystem restart
        // to reset the whole SoC (thyme, 2026-12-19: cnss-daemon ended
        // with status 0 once a second, the module was loaded anyway, and
        // at 97 seconds — forty-one seconds after the load, fs_ready
        // never written — the kernel panicked on the WLAN subsystem
        // crash). Refusing after the load was too late: the timer was
        // already running in the kernel. A recovery without WLAN is
        // usable; one that reboots itself is not, so this fails closed
        // and the module is never loaded.
        daemons_ready()?;
        // The partition the firmware files are read from is mounted once for
        // the whole list rather than once for each file in it: mounting asks
        // the table for the partition and then the kernel for every mount, so
        // asking again for each of the thirty-odd files reads and parses the
        // same two files thirty-odd times over for one answer.
        let mounted = match cfg.firmware.iter().find_map(|f| f.partition.as_deref()) {
            Some(partition) => Some((partition, skyward_block::fstab::mount(partition).with_context(|| format!("mount {partition} for the WLAN firmware"))?)),
            None => None,
        };
        for file in &cfg.firmware {
            place(file, mounted.as_ref())?;
        }
        // What a phone's own start does before it loads the driver, and what
        // the driver reads as it comes up: this phone's driver asks the IPA
        // offload whether its SMMU is on, and only the IPA's own firmware
        // answers, which nothing loads in a recovery until it is asked to.
        write_all(&cfg.before)?;
        log_modules(modules, &cfg.modules);
        // A driver the kernel builds in is already in /sys/module under the
        // name its `.modinfo` declares (`name=wlan` for
        // `qca_cld3_qca6390.ko`): the A17 port's homokernel has
        // CONFIG_QCA_CLD_WLAN=y, and the module file beside the installed
        // system is built for another kernel (vermagic 4.19.157) and
        // refused with ENOEXEC, though the driver itself is there from
        // boot. Load only what the kernel does not carry already.
        let (carried, loading): (Vec<String>, Vec<String>) = cfg.modules.iter().cloned().partition(|name| module_in_kernel(modules, name));
        for name in &carried {
            let _ = skyward_sys::kmsg(&format!("WLAN module {name} is built into the kernel already, not loaded as a module"));
        }
        let loaded = match skyward_modules::load_with(modules, &loading, &cfg.module_params) {
            Ok(loaded) => loaded,
            Err(e) => {
                // A module the kernel refuses — a vermagic or a symbol
                // that does not match the kernel running — is a fact the
                // log has to carry with the refusal itself, not only as
                // the bring-up's failure further up.
                let _ = skyward_sys::kmsg(&format!("loading the WLAN modules failed: {e:#}"));
                return Err(e);
            }
        };
        for path in loaded {
            skyward_sys::kmsg(&format!("loaded {}", path.display()))?;
        }
        // What the phone's own start sets for the driver, in its order: the
        // firmware's cold-boot calibration starts on fs_ready, and ON to the
        // driver's own device is what makes it create the interface once the
        // firmware answers. The daemons the firmware answers through were
        // waited for before the module was loaded; this writes what the
        // phone's own start writes, and nothing here starts a firmware
        // whose daemons are not up.
        log_platform();
        write_all(&cfg.writes)?;
        let until = Instant::now() + INTERFACE_WAIT;
        while !net.exists() {
            ensure!(Instant::now() < until, "the driver made no {} in {} seconds", cfg.interface, INTERFACE_WAIT.as_secs());
            thread::sleep(Duration::from_millis(20));
        }
    }
    iface::set_up(&cfg.interface, true)
}

/// Write each of `what` to its file, in the order the phone's own start
/// writes them. A file the phone has none of is passed over, as the phone's
/// own start passes over what it has none of. A file that refuses the value
/// is given the others kept beside it, as a driver words its switch values
/// in the version of the kernel it was built for, and the one it answers to
/// is not always the one the installed system writes.
fn write_all(what: &[skyward_config::Write]) -> Result<()> {
    // When each write lands, from the first of them: on this phone the
    // writes are fs_ready, which starts the firmware's cold-boot
    // calibration, and then ON, which a driver still calibrating may
    // refuse with EINVAL. How far apart the two landed is part of what a
    // refusal has to be read against, and the kernel log's own stamps
    // alone do not say which write they belong to.
    let began = Instant::now();
    for w in what {
        log_node(&w.path);
        let mut last: Option<std::io::Error> = None;
        let mut took: Option<&str> = None;
        for value in std::iter::once(w.value.as_str()).chain(w.also.iter().map(String::as_str)) {
            match fs::write(&w.path, value) {
                Ok(()) => {
                    let _ = skyward_sys::kmsg(&format!(
                        "wrote {} to {} at +{} ms",
                        value.trim(),
                        w.path,
                        began.elapsed().as_millis()
                    ));
                    took = Some(value);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    skyward_sys::kmsg(&format!(
                        "the phone has no {} ({}), so {} is not written",
                        w.path,
                        errno_name(e.raw_os_error()),
                        value.trim()
                    ))?;
                    took = Some(value);
                    break;
                }
                Err(e) => {
                    // Each refusal is said with its errno as it happens,
                    // not only the last: a switch that refuses one value
                    // with EINVAL and the next with EACCES is two facts,
                    // and which base image and driver state they came
                    // from is only in the log if they are written there.
                    let _ = skyward_sys::kmsg(&format!(
                        "{} refuses {} with {} ({:?}) at +{} ms",
                        w.path,
                        value.trim(),
                        errno_name(e.raw_os_error()),
                        e.raw_os_error(),
                        began.elapsed().as_millis()
                    ));
                    last = Some(e);
                }
            }
        }
        match (took, last) {
            (Some(value), _) if value != w.value => {
                skyward_sys::kmsg(&format!("{} takes {} rather than {}", w.path, value.trim(), w.value.trim()))?;
            }
            (Some(_), _) => {}
            (None, Some(e)) => return Err(e).with_context(|| format!("write {} to {}", w.value.trim(), w.path)),
            (None, None) => unreachable!("a write is given at least one value"),
        }
    }
    Ok(())
}

/// The WLAN platform devices the phone has, each with the driver bound
/// to it where one is. The device tree makes the device whether the
/// driver is built in or a module; the binding is the platform driver's
/// own doing, and whether it has happened is part of what a refused
/// switch value has to be read against.
fn platform_devices() -> Vec<(String, Option<String>)> {
    let Ok(entries) = fs::read_dir("/sys/bus/platform/devices") else { return Vec::new() };
    let mut devices: Vec<(String, Option<String>)> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains("cnss"))
        .map(|e| {
            let driver = fs::read_link(e.path().join("driver"))
                .ok()
                .and_then(|at| at.file_name().map(|n| n.to_string_lossy().into_owned()));
            (e.file_name().to_string_lossy().into_owned(), driver)
        })
        .collect();
    devices.sort();
    devices
}

/// Whether the phone has the platform device the WLAN's module starts
/// against. Where it is absent the module has nothing to start against,
/// and this phone's kernel goes down rather than the module failing to
/// load, so it is not loaded at all.
fn platform_ready() -> bool {
    !platform_devices().is_empty()
}

/// Say which WLAN platform devices there are and whether a driver is
/// bound to each, at the points where that is about to matter. This
/// observes; it does not gate. A base image whose init and ueventd are of
/// another generation can leave the driver's switch refusing every value
/// with EINVAL, and whether the platform device was bound by then is one
/// of the things that has to be in the log to tell why.
fn log_platform() {
    let devices = platform_devices();
    if devices.is_empty() {
        let _ = skyward_sys::kmsg("the phone has no WLAN platform device");
    }
    for (device, driver) in devices {
        let _ = skyward_sys::kmsg(&match driver {
            Some(driver) => format!("WLAN platform device {device} is bound to driver {driver}"),
            None => format!("WLAN platform device {device} has no driver bound"),
        });
    }
}

/// The daemons the WLAN firmware answers through: the nameserver it is
/// found by and the CNSS daemon that speaks for it.
const DAEMONS: [&str; 2] = ["qrtr-ns", "cnss-daemon"];

/// Whether a process runs `daemon`: the program itself, or the installed
/// system's linker carrying it as `linker64 PROGRAM ...`, which the
/// program's `/proc` name alone does not show.
fn daemon_running(daemon: &str) -> bool {
    fs::read_dir("/proc").is_ok_and(|entries| {
        entries.flatten().any(|e| {
            e.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit()) && named_for(&e.path(), daemon)
        })
    })
}

/// Whether the process whose `/proc` entry is `entry` is `daemon`, by its
/// own name or by the program word after the installed system's linker.
fn named_for(entry: &Path, daemon: &str) -> bool {
    if fs::read_to_string(entry.join("comm")).is_ok_and(|comm| comm.trim() == daemon) {
        return true;
    }
    let Ok(raw) = fs::read(entry.join("cmdline")) else { return false };
    raw.split(|b| *b == 0)
        .take(2)
        .any(|word| Path::new(&*String::from_utf8_lossy(word)).file_name().and_then(|n| n.to_str()) == Some(daemon))
}

/// Wait until both WLAN daemons are running and stay running, and say
/// in the log how each stands. An error means the firmware must not be
/// started: see the gate in [`bring_up`].
fn daemons_ready() -> Result<()> {
    let until = Instant::now() + DAEMON_WAIT;
    let mut since: Option<Instant> = None;
    loop {
        if DAEMONS.iter().all(|daemon| daemon_running(daemon)) {
            let since = *since.get_or_insert_with(Instant::now);
            if since.elapsed() >= DAEMON_STABLE {
                for daemon in DAEMONS {
                    let _ = skyward_sys::kmsg(&format!("{daemon} is running"));
                }
                return Ok(());
            }
        } else {
            since = None;
        }
        if Instant::now() >= until {
            for daemon in DAEMONS {
                let _ = skyward_sys::kmsg(&format!("{daemon} is {}running", if daemon_running(daemon) { "" } else { "not " }));
            }
            bail!("the WLAN daemons are not running, so the firmware is not started and the WLAN stays off");
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Say how a driver's switch node stands before it is written: whether it
/// is there, and the owner and mode it was made with. A node made late,
/// or made for another owner by another generation of ueventd rules,
/// refuses differently from a driver that is not ready, and the log has
/// to carry which it was. The label another generation's policy put on
/// it, and whether that policy is enforcing, are carried too: a refusal
/// that is the policy's reads as the driver's own EINVAL without them.
fn log_node(path: &str) {
    match fs::metadata(path) {
        Ok(m) => {
            let _ = skyward_sys::kmsg(&format!(
                "{path} is there: mode {:o}, owner {}:{}, character device {}, SELinux context {}, enforcing {}",
                m.mode() & 0o7777,
                m.uid(),
                m.gid(),
                m.file_type().is_char_device(),
                selinux_context(path).as_deref().unwrap_or("unread"),
                selinux_enforcing().as_deref().unwrap_or("unread")
            ));
        }
        Err(e) => {
            let _ = skyward_sys::kmsg(&format!("{path} is not there: {} ({e})", errno_name(e.raw_os_error())));
        }
    }
}

/// The SELinux context a file is labelled with, where the policy labels
/// it and the label can be read.
fn selinux_context(path: &str) -> Option<String> {
    use std::ffi::CString;
    let path = CString::new(path).ok()?;
    let name = CString::new("security.selinux").ok()?;
    let mut buf = vec![0u8; 256];
    let read = unsafe {
        libc::getxattr(
            path.as_ptr(),
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if read <= 0 {
        return None;
    }
    buf.truncate(read as usize);
    let text = String::from_utf8_lossy(&buf);
    Some(text.trim_end_matches('\0').trim().to_string())
}

/// Whether the running policy is enforcing, as the kernel says it: `1`
/// enforcing, `0` permissive, where SELinux is there at all.
fn selinux_enforcing() -> Option<String> {
    fs::read_to_string("/sys/fs/selinux/enforce").ok().map(|text| text.trim().to_string())
}

/// Say which module files are about to be loaded and what kernel each was
/// built for, against the kernel running. A module taken from the
/// installed vendor over a base image of another generation may be built
/// for another kernel than the one running, and then it half-loads or
/// the kernel refuses it; which file, and its vermagic beside the running
/// kernel's release, is what tells that apart from a driver that is
/// merely not ready. This observes; it does not gate the load.
fn log_modules(modules: &[PathBuf], names: &[String]) {
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|text| text.trim().to_string())
        .unwrap_or_else(|_| "unread".to_string());
    for name in names {
        let file = format!("{name}.ko");
        match modules.iter().map(|dir| dir.join(&file)).find(|path| path.is_file()) {
            Some(path) => {
                let _ = skyward_sys::kmsg(&format!(
                    "WLAN module {} is {}, vermagic {}, kernel running {kernel}",
                    path.display(),
                    file,
                    module_vermagic(&path).as_deref().unwrap_or("unread")
                ));
            }
            None => {
                let _ = skyward_sys::kmsg(&format!("WLAN module {file} is in none of {modules:?}, kernel running {kernel}"));
            }
        }
    }
}

/// What kernel a module file says it was built for, from the `vermagic=`
/// its `.modinfo` carries, where it carries one that can be read.
fn module_vermagic(path: &Path) -> Option<String> {
    let data = fs::read(path).ok()?;
    let at = data.windows(9).position(|window| window == b"vermagic=")? + 9;
    let rest = &data[at..];
    let end = rest.iter().position(|byte| *byte == 0).unwrap_or(rest.len());
    let text = String::from_utf8_lossy(&rest[..end]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Whether the module `name` the configuration names is already in the
/// kernel — built in, or loaded — as `/sys/module` knows it by the name its
/// `.modinfo` carries (`name=wlan` for `qca_cld3_qca6390.ko`). A kernel that
/// builds the driver in has it there from boot; handing it the `.ko` beside
/// the installed system then asks another kernel's module to load, refused
/// with ENOEXEC (thyme's A17 port, 2026-12-22: homokernel builds
/// CONFIG_QCA_CLD_WLAN=y, the vendor's module is for a 4.19.157 kernel).
fn module_in_kernel(modules: &[PathBuf], name: &str) -> bool {
    let file = format!("{name}.ko");
    let Some(path) = modules.iter().map(|dir| dir.join(&file)).find(|path| path.is_file()) else { return false };
    module_name(&path).is_some_and(|name| Path::new("/sys/module").join(name).exists())
}

/// The name a module file gives itself in its `.modinfo` (`name=wlan`),
/// where it carries one that can be read.
fn module_name(path: &Path) -> Option<String> {
    let data = fs::read(path).ok()?;
    let mut rest = &data[..];
    while let Some(at) = rest.windows(5).position(|window| window == b"name=") {
        let after = &rest[at + 5..];
        let end = after.iter().position(|byte| *byte == 0).unwrap_or(after.len());
        let name = String::from_utf8_lossy(&after[..end]).trim().to_string();
        if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Some(name);
        }
        rest = if end < after.len() { &after[end + 1..] } else { &[] };
    }
    None
}

/// Put a file the driver asks for where the firmware loader looks. One the
/// phone may be without is passed over where the phone has none, and the
/// loader then tells the driver so, as it does in the phone's own system.
///
/// `mounted` is the partition the files are read from, mounted once for the
/// whole list by the caller: a file's own `partition` is taken as given
/// there, which is the one partition this phone's list names.
fn place(file: &Firmware, mounted: Option<&(&str, PathBuf)>) -> Result<()> {
    let to = Path::new(FIRMWARE).join(&file.name);
    let dir = to.parent().expect("a firmware file is in a folder");
    fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
    // A file already in place is the one this wrote before, and the ramdisk
    // it is in lives as long as this recovery does: a second start of the
    // driver reads what is there rather than copying it all over again.
    if to.is_file() {
        return Ok(());
    }
    let held = |path: &Path| match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if file.optional && e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    };
    let bytes = match (&file.partition, mounted) {
        (None, _) => held(Path::new(&file.path)).with_context(|| format!("read {}", file.path))?,
        (Some(partition), Some((named, at))) => {
            // As the phone's own table mounts it, which names the partition
            // of the slot the phone runs from, and says what it holds: the
            // modem partition is a DOS filesystem, which mount_ro does not
            // try. The recovery mounts it at startup for the secure world's
            // apps, and what shows there is taken as it is.
            ensure!(*named == partition.as_str(), "{partition} is not the {named} mounted for the WLAN firmware");
            held(&at.join(&file.path)).with_context(|| format!("read {} on {partition}", file.path))?
        }
        (Some(partition), None) => bail!("{partition} is not mounted for {}", file.name),
    };
    match bytes {
        Some(bytes) => fs::write(&to, bytes).with_context(|| format!("write {}", to.display())),
        None => skyward_sys::kmsg(&format!("the phone has no {}, and the driver starts without it", file.path)),
    }
}

/// Start the supplicant on the interface, and wait for its control socket.
fn start_supplicant(cfg: &Config, libraries: Option<&Path>) -> Result<(Child, PathBuf)> {
    let home = Path::new(HOME);
    let sockets = home.join("sockets");
    fs::create_dir_all(&sockets).with_context(|| format!("make {}", sockets.display()))?;
    fs::set_permissions(home, fs::Permissions::from_mode(0o755)).with_context(|| format!("open {} to the supplicant", home.display()))?;
    std::os::unix::fs::chown(&sockets, Some(WIFI), Some(WIFI)).with_context(|| format!("give {} to the supplicant", sockets.display()))?;
    fs::set_permissions(&sockets, fs::Permissions::from_mode(0o770)).with_context(|| format!("keep {} to the supplicant", sockets.display()))?;
    let settings = home.join("wpa_supplicant.conf");
    fs::write(&settings, format!("ctrl_interface={}\nupdate_config=0\np2p_disabled=1\npmf=1\nsae_pwe=2\n", sockets.display()))
        .with_context(|| format!("write {}", settings.display()))?;
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o644)).with_context(|| format!("open {} to the supplicant", settings.display()))?;
    let socket = sockets.join(&cfg.interface);
    // One an earlier run left would answer nothing.
    if socket.exists() {
        fs::remove_file(&socket).with_context(|| format!("take away {}", socket.display()))?;
    }
    // The libraries the supplicant is given, in the order they are tried:
    // the configuration's first, and the bundle the vendor interface was
    // built against after them. Where the installed system is of a newer
    // generation than that vendor interface, its shared libraries do not
    // load beside the older libc++ the bundle carries — the system's
    // liblog asks the newer libc++ for a symbol the older one lacks — and
    // the supplicant, which needs the bundle's OpenSSL, ends at once. The
    // bundle first, the vendor partition's own folders next and the
    // recovery's own shared libraries last is the set of the same
    // generation the recovery's own programs run on, and is tried next
    // (thyme's A17 port over a vndk 30 vendor, 2026-12-22).
    let mut tries: Vec<Vec<String>> = vec![cfg.libraries.clone()];
    if let Some(dir) = libraries {
        tries[0].push(dir.to_string_lossy().into_owned());
        let mut fallback = vec![dir.to_string_lossy().into_owned()];
        fallback.extend(cfg.libraries.iter().filter(|l| !l.starts_with("/mnt/system")).cloned());
        fallback.push("/system/lib64".to_string());
        tries.push(fallback);
    }
    let last = tries.len() - 1;
    // The supplicant is the installed system's own, and is run through
    // the linker its build came with, as every program of the installed
    // system is (see services::program).
    let args: Vec<String> = vec![
        "-i".to_string(),
        cfg.interface.clone(),
        "-D".to_string(),
        "nl80211".to_string(),
        "-c".to_string(),
        settings.to_string_lossy().into_owned(),
    ];
    for (attempt, path) in tries.iter().enumerate() {
        // One an earlier attempt left would answer nothing.
        if socket.exists() {
            fs::remove_file(&socket).with_context(|| format!("take away {}", socket.display()))?;
        }
        // The configured libraries are the installed system's own set and
        // the supplicant runs on the installed system's linker with them,
        // as every program of the installed system does (see
        // services::program). The fallback set is the recovery's own
        // libraries: run through the installed system's linker they end
        // with SIGSEGV, and through the recovery's own, which is the one
        // they were built for, they stay up.
        let mut command = match attempt {
            0 => crate::services::program(&cfg.supplicant, &args),
            _ => {
                let mut run = Command::new(&cfg.supplicant);
                run.args(&args);
                run
            }
        };
        command.env("LD_LIBRARY_PATH", path.join(":")).current_dir("/").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = command.spawn().with_context(|| format!("start {}", cfg.supplicant))?;
        let until = Instant::now() + SOCKET_WAIT;
        loop {
            if socket.exists() {
                return Ok((child, socket));
            }
            if let Some(status) = child.try_wait().context("look at wpa_supplicant")? {
                if attempt == last {
                    bail!("wpa_supplicant ended as it started: {status}");
                }
                break;
            }
            if Instant::now() >= until {
                end(&mut child, None);
                bail!("wpa_supplicant opened no control socket in {} seconds", SOCKET_WAIT.as_secs());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    unreachable!("the loop either returns the supplicant or ends on its last attempt")
}

/// End the supplicant: asked to, where it can be, and killed after a while.
fn end(child: &mut Child, control: Option<&Control>) {
    if let Some(c) = control {
        let _ = c.ask("TERMINATE");
        let until = Instant::now() + END_WAIT;
        while Instant::now() < until {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}
