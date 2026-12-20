use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use skyward_config::{ramdisk, DeviceConfig};
#[cfg(target_os = "android")]
use skyward_programs::secure::Started;
use skyward_sys::{bcb, Power};
use skyward_vab::SnapshotState;
use std::path::{Path, PathBuf};

#[cfg(target_os = "android")]
mod backup;
mod browser;
#[cfg(target_os = "android")]
mod decrypt;
#[cfg(target_os = "android")]
mod filework;
#[cfg(target_os = "android")]
mod haptics;
#[cfg(target_os = "android")]
mod input;
#[cfg(target_os = "android")]
mod keys;
mod kept;
#[cfg(target_os = "android")]
mod merge;
#[cfg(target_os = "android")]
mod modules;
#[cfg(target_os = "android")]
mod partwork;
#[cfg(target_os = "android")]
mod pty;
#[cfg(target_os = "android")]
mod readings;
#[cfg(target_os = "android")]
mod refit;
#[cfg(target_os = "android")]
mod relabel;
#[cfg(target_os = "android")]
mod secure;
mod secret;
#[cfg(target_os = "android")]
mod services;
#[cfg(target_os = "android")]
mod settings;
#[cfg(target_os = "android")]
#[cfg(target_os = "android")]
mod ui;
#[cfg(target_os = "android")]
mod updates;
#[cfg(any(target_os = "android", test))]
mod waveform;
#[cfg(target_os = "android")]
mod wipe;
#[cfg(target_os = "android")]
mod wlan;
mod wifi;
#[cfg(any(target_os = "android", test))]
mod wlan_shield;

#[derive(Parser)]
#[command(name = "skyward", version, about = "Skyward recovery")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print what the About page shows, plus a partition summary.
    Info {
        /// Device configuration, e.g. devices/nezha.toml.
        #[arg(long)]
        config: String,
    },
    /// Print the suffix of the slot the phone runs from and, where the
    /// phone's boot control runs, what it holds of each slot.
    Slot,
    /// List modules in dependency load order from a source directory.
    Modules {
        #[arg(long, default_value = "/vendor/lib/modules")]
        source: String,
    },
    /// Load kernel modules and their dependencies from the configured
    /// sources; with no names, the configuration's own list.
    Load {
        #[arg(long, default_value = "/skyward/device.toml")]
        config: String,
        names: Vec<String>,
    },
    /// Run as the recovery service (what init starts as /system/bin/recovery).
    Recovery,
    /// Ask the running recovery to make this start permanent, for the
    /// connected computer's one-click tool. This uses the same local control
    /// socket as adbd; no network listener is opened.
    #[cfg(target_os = "android")]
    InstallSelf,
    /// Reboot through init: system, recovery, fastboot, bootloader, edl, or
    /// off.
    Reboot { target: String },
    /// Print the bootloader control block in misc.
    Bcb,
    /// Print the logical partition metadata in super.
    Lp {
        /// The super partition, or an image of its start.
        #[arg(long = "super", default_value = "/dev/block/by-name/super")]
        super_dev: PathBuf,
        /// Metadata slot: 0 for _a, 1 for _b. Defaults to the booted slot.
        #[arg(long)]
        slot: Option<u32>,
    },
    /// Tell what a package or image is, the way the installer reads it.
    Identify { file: PathBuf },
    /// Discard all a block device holds and write zeros over its start, as
    /// a factory reset erases the data partition.
    #[cfg(target_os = "android")]
    Discard { device: PathBuf },
    /// Make a filesystem on a block device, f2fs or ext4, as a factory
    /// reset makes /metadata afresh.
    #[cfg(target_os = "android")]
    Mkfs { device: PathBuf, filesystem: String },
    /// Rebuild the boot image a KernelPatch package patched: its ramdisk
    /// and header stay, the patched kernel takes the old one's place, and
    /// the vbmeta image and footer are made afresh.
    #[cfg(target_os = "android")]
    Kpatch { boot: PathBuf, kernel: PathBuf, out: PathBuf },
    /// Strip the kernel patch image a KernelPatch package embedded, keeping
    /// the recovery's ramdisk and the header that reaches it. A manager's
    /// own uninstall puts back the boot image it saved before it patched,
    /// which takes a recovery made permanent since with it.
    #[cfg(target_os = "android")]
    Unpatch {
        /// The boot partition; the booted slot's by default.
        #[arg(long)]
        boot: Option<PathBuf>,
        /// Write the stripped image here instead of to the partition.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Map the booted slot's partitions from super and mount them read-only.
    Mount,
    /// Unmount what `mount` mounted and remove its device-mapper devices.
    Umount,
    /// Print where an update stands: its state, the slot it came from, each
    /// snapshot as libsnapshot keeps it and as the kernel maps it, and the
    /// kernel's snapshot targets.
    Update,
    /// Merge the update into the slot the phone runs from, starting the
    /// merge where it has not begun, and follow it to its end.
    #[cfg(target_os = "android")]
    Merge,
    /// Keep the configuration's programs that this phone runs, and those
    /// its partitions name for its keys, going until stopped.
    #[cfg(target_os = "android")]
    Services {
        #[arg(long, default_value = "/skyward/device.toml")]
        config: String,
    },
    /// Print what the installed system's partitions say to do to use the
    /// phone's keys, in order, and do none of it. A build of the hardware
    /// the phone's init names as the phone starts is named first where it
    /// has no name yet.
    #[cfg(target_os = "android")]
    Keys,
    /// List the display connectors, their modes, CRTCs and planes.
    #[cfg(target_os = "android")]
    Kms {
        #[arg(long, default_value = "/dev/dri/card0")]
        card: String,
    },
    /// Play the vibration motor's click once, or the ticks of the screen
    /// going off by the power key, saying how strongly and for how long.
    #[cfg(target_os = "android")]
    Haptic {
        #[arg(long, default_value = "/skyward/device.toml")]
        config: String,
        /// Where on the strength slider, from 0 at its left end to 1 at its
        /// right.
        #[arg(long, default_value_t = skyward_ui::app::SLIDER_START)]
        position: f32,
        /// Play the ticks of the screen going off instead of the click.
        #[arg(long)]
        ticks: bool,
    },
    /// Save what the panel shows, as raw RGBA files cap-000.rgba onwards.
    #[cfg(target_os = "android")]
    Capture {
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        count: u32,
        /// Pause between captures, in milliseconds.
        #[arg(long, default_value_t = 100)]
        interval: u64,
        #[arg(long, default_value = "/dev/dri/card0")]
        card: String,
    },
    /// Set the system clock from the RTC and the offset Android keeps on
    /// persist, as the recovery does when it starts, and print the time in
    /// China, whose zone the clock keeps until the installed system's is
    /// known or another is chosen.
    #[cfg(target_os = "android")]
    Clock,
    /// Say whether a service has registered with the phone's service
    /// directory, such as android.hardware.security.keymint.IKeyMintDevice/default.
    #[cfg(target_os = "android")]
    Service { name: String },
    /// Report the phone's key service and, given a key directory Android
    /// wrote, unwrap the key it holds and say how long it is.
    #[cfg(target_os = "android")]
    Keymint {
        #[arg(long, default_value = "/metadata/vold/metadata_encryption/key")]
        key: PathBuf,
        /// Report instead what the key service keeps under this name, such
        /// as profile_key_name_decrypt_999.
        #[arg(long)]
        alias: Option<String>,
        /// Ask the key service to hand the key over as raw bytes, the way
        /// the phone's own storage code asks for a key the storage
        /// hardware holds, and print how long an answer came.
        #[arg(long)]
        export: bool,
        /// Reach the key service without agreeing the shared HMAC key with
        /// it first, to tell apart a service that refuses every blob because
        /// the agreement went wrong from one that refuses them for another
        /// reason.
        #[arg(long)]
        no_agree: bool,
        /// Ask the key service to make a key of nothing, which needs no
        /// blob: what it answers says whether a call with parameters is
        /// understood at all.
        #[arg(long)]
        generate: bool,
        /// Make a key of its own with the service and open a decryption
        /// with it, then with the key the phone kept: what is answered says
        /// whether a refusal is about the call or about the key.
        #[arg(long)]
        selftest: bool,
        /// Try the key the directory holds against each way its binding may
        /// be named, and say what the key service answered to each.
        #[arg(long)]
        bindings: bool,
    },
    /// Say what the phone's credential service answers, which takes no
    /// credential and changes nothing.
    #[cfg(target_os = "android")]
    Gatekeeper,
    /// Say what the phone's weaver says of itself, which reads no slot and
    /// changes nothing.
    #[cfg(target_os = "android")]
    Weaver,
    /// Open the data partition with the key the phone keeps for it, check
    /// it and mount it writable as the phone does, and open each user's
    /// files that open; the owner's shared storage then shows at /sdcard.
    #[cfg(target_os = "android")]
    Data {
        /// What a user would type at their screen lock, where one is set.
        /// A wrong one is counted against that user by the phone's secure
        /// world, the same as a wrong try on the screen itself.
        #[arg(long)]
        credential: Option<String>,
        /// Close the data partition instead, as a factory reset does before
        /// it erases it: every other program holding it ends first.
        #[arg(long, conflicts_with = "credential")]
        close: bool,
    },
    /// Drive the panel and touchscreen with the recovery UI.
    #[cfg(target_os = "android")]
    Ui {
        #[arg(long, default_value = "/skyward/device.toml")]
        config: std::path::PathBuf,
        #[arg(long, default_value = "/skyward/MiSansVF.ttf")]
        font: std::path::PathBuf,
        /// The terminal's monospaced typeface.
        #[arg(long, default_value = "/skyward/KirkMono-Regular.ttf")]
        mono: std::path::PathBuf,
        /// After each frame, also write it as raw RGBA to this file.
        #[arg(long)]
        dump: Option<std::path::PathBuf>,
    },
}

fn main() -> Result<()> {
    // init starts the recovery service by path with no arguments. Arguments
    // mean a command run from a shell instead: the service takes the port
    // down to "none" as it starts, which ends the adb and file-transfer
    // session a computer already has, so a command named this way must not
    // start the service. The commands linked to this binary by other names
    // are taken below, and a command spelled out after "recovery" is parsed
    // by the argument parser like any other.
    let started_as = std::env::args_os().next().unwrap_or_default();
    let name = Path::new(&started_as).file_name().unwrap_or_default();
    let rest: Vec<_> = std::env::args_os().skip(1).collect();
    if name == "recovery" && rest.is_empty() {
        return recovery();
    }
    // Install scripts run the commands linked to this binary by their names.
    let args = rest;
    if let Some(code) = skyward_install::commands::run(name, &args) {
        std::process::exit(code);
    }
    match Cli::parse().cmd {
        Cmd::Info { config } => info(&config),
        Cmd::Slot => slot(),
        Cmd::Modules { source } => modules(&source),
        Cmd::Load { config, names } => {
            let cfg = DeviceConfig::load(&config)?;
            let names = if names.is_empty() { cfg.modules.load.clone() } else { names };
            for path in load_modules(&cfg, &names)? {
                println!("{}", path.display());
            }
            Ok(())
        }
        Cmd::Recovery => recovery(),
        #[cfg(target_os = "android")]
        Cmd::InstallSelf => ui::ask_to_install_self(),
        Cmd::Reboot { target } => {
            let p = Power::parse(&target).ok_or_else(|| anyhow!("unknown target {target:?}"))?;
            skyward_sys::power(p)
        }
        Cmd::Bcb => {
            let b = bcb::read(&bcb::misc())?;
            println!("command = {:?}", b.command);
            println!("args    = {:?}", b.args);
            println!("request = {:?}", b.request());
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Discard { device } => skyward_block::erase::discard(&device),
        #[cfg(target_os = "android")]
        Cmd::Mkfs { device, filesystem } => skyward_block::erase::make(&device, &filesystem, &[], false),
        #[cfg(target_os = "android")]
        Cmd::Kpatch { boot, kernel, out } => kpatch(&boot, &kernel, &out),
        #[cfg(target_os = "android")]
        Cmd::Unpatch { boot, out } => unpatch(boot.as_deref(), out.as_deref()),
        Cmd::Lp { super_dev, slot } => lp(&super_dev, slot),
        Cmd::Update => update(),
        #[cfg(target_os = "android")]
        Cmd::Merge => {
            let slot = booted_slot()?;
            let start = skyward_vab::standing(slot)? == skyward_vab::Standing::Waiting;
            let end = merge::run(slot, start, &mut |m| println!("{m:?}"))?;
            println!("ended {end:?}");
            Ok(())
        }
        Cmd::Identify { file } => identify(&file),
        Cmd::Mount => {
            let mounts = skyward_vab::mount_partitions(booted_slot()?)?;
            for d in &mounts.damaged {
                println!("damaged: {d}");
            }
            for m in &mounts.partitions {
                println!("{:<14} {:<16} {:<18} {}", m.partition, m.device.display(), m.mount_point.display(), m.filesystem);
            }
            Ok(())
        }
        Cmd::Umount => skyward_vab::unmount_partitions(booted_slot()?),
        #[cfg(target_os = "android")]
        Cmd::Services { config } => {
            let slot = booted_slot()?;
            let props = skyward_info::installed_props(slot)?;
            let cfg = DeviceConfig::load(&config)?;
            let services: Vec<Started> = cfg.services.iter().filter(|s| s.runs_on(&props)).cloned().map(Started::from).collect();
            let libraries = secure::libraries()?;
            services::start(&services, libraries.as_deref())?;
            keys::start(&keys::found(slot, libraries.as_deref())?.steps?, &module_folders(&cfg)?)?;
            loop {
                std::thread::park();
            }
        }
        #[cfg(target_os = "android")]
        Cmd::Keys => {
            for line in keys::describe(&keys::found(booted_slot()?, secure::libraries()?.as_deref())?.steps?) {
                println!("{line}");
            }
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Kms { card } => {
            print!("{}", skyward_ui::surface::kms::report(&card)?);
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Haptic { config, position, ticks } => {
            let haptics = DeviceConfig::load(&config)?.haptics.context("the configuration describes no vibration motor")?;
            haptics::probe(&haptics, position, ticks)
        }
        #[cfg(target_os = "android")]
        Cmd::Capture { out, count, interval, card } => {
            std::fs::create_dir_all(&out).with_context(|| format!("create {}", out.display()))?;
            for i in 0..count {
                let t0 = std::time::Instant::now();
                let c = skyward_ui::surface::kms::capture(&card)?;
                let path = out.join(format!("cap-{i:03}.rgba"));
                std::fs::write(&path, &c.data).with_context(|| format!("write {}", path.display()))?;
                println!("{} {}x{} in {} ms", path.display(), c.w, c.h, t0.elapsed().as_millis());
                std::thread::sleep(std::time::Duration::from_millis(interval));
            }
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Clock => {
            let ms = skyward_sys::clock::set_from_rtc()?;
            let china = skyward_ui::app::listed(skyward_ui::app::FIRST_ZONE).context("the first zone is one listed")?;
            println!("{}", skyward_ui::fmt::datetime(skyward_ui::Lang::En, (ms / 1000) as i64, skyward_ui::fmt::rules(china)));
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Service { name } => {
            let binder = skyward_binder::driver::Binder::open()?;
            let described = if skyward_binder::service::declared(&binder, &name)? { "described" } else { "not described" };
            let running = match skyward_binder::service::find(&binder, &name)? {
                Some(_) => "registered",
                None => "not registered",
            };
            println!("{name} is {described} and {running}");
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Keymint { key, alias, export, no_agree, generate, selftest, bindings } => {
            let binder = skyward_binder::driver::Binder::open()?;
            let hardware = skyward_binder::driver::Binder::hardware()?;
            let service = match no_agree {
                true => skyward_crypto::keymint::KeyMint::open_without_agreement(&binder, &hardware)?,
                false => skyward_crypto::keymint::KeyMint::open(&binder, &hardware)?,
            };
            let hw = service.hardware()?;
            println!("keymint {} version {} at security level {} by {}", hw.name, hw.version, hw.security_level, hw.author);
            if selftest {
                let stored = skyward_crypto::keystore::StoredKey::load(&key)?;
                return stored.selftest(&service);
            }
            if let Some(alias) = alias {
                let held = skyward_crypto::keystore2::key_blob(Path::new(skyward_crypto::keystore2::DATABASE), &alias)?;
                println!("{alias} is a key of {} bytes", held.len());
                for (tag, value) in service.authorizations(&held, &[])? {
                    println!("  tag {tag} = {value} ({value:#x})");
                }
                match service.usable(&held, &[]) {
                    Ok(()) => println!("the key service unwraps it and will use it"),
                    Err(e) => println!("the key service will not use it: {e:#}"),
                }
                return Ok(());
            }
            if generate {
                match service.probe_make_key() {
                    Ok(code) => println!("making a key of nothing answered with the service's code {code}"),
                    Err(e) => println!("making a key of nothing failed before the service answered: {e:#}"),
                }
                return Ok(());
            }
            let stored = skyward_crypto::keystore::StoredKey::load(&key)?;
            if export {
                // The way the phone's own storage code asks for a key the
                // storage hardware holds: nothing is bound to the ask, and
                // what comes back is the key wrapped for this start only.
                let blob = stored.key_blob().context("this key is wrapped by a secret, not by the key service")?;
                match service.ephemeral_storage_key(blob) {
                    Ok(raw) => println!("the key service handed over {} bytes for this start", raw.len()),
                    Err(e) => println!("the key service would not hand the key over: {e:#}"),
                }
                return Ok(());
            }
            match stored.authorizations(&service) {
                Ok(list) => {
                    for (tag, value) in list {
                        println!("  tag {tag} = {value}");
                    }
                }
                Err(e) => println!("what the key may be used for: {e:#}"),
            }
            if bindings {
                // A key bound to a directory is refused as an invalid blob
                // unless the call names the binding, so each way a build
                // might have written it is tried and the answers compared.
                use skyward_crypto::keymaster::{TAG_APPLICATION_DATA, TAG_APPLICATION_ID};
                let blob = stored.key_blob().context("this key is wrapped by a secret, not by the key service")?;
                let nonce = [0u8; 12];
                for (what, value) in skyward_crypto::keystore::binding_values(&key)? {
                    let named: [(&str, Vec<(i32, Vec<u8>)>); 4] = [
                        ("as the id", vec![(TAG_APPLICATION_ID, value.clone())]),
                        ("as the data", vec![(TAG_APPLICATION_DATA, value.clone())]),
                        ("as both", vec![(TAG_APPLICATION_ID, value.clone()), (TAG_APPLICATION_DATA, value.clone())]),
                        ("as nothing", Vec::new()),
                    ];
                    for (how, bindings) in named {
                        match service.probe_binding(blob, &nonce, &bindings) {
                            Ok(0) => println!("{what}, named {how}: taken"),
                            Ok(code) => println!("{what}, named {how}: refused with {code}"),
                            Err(e) => println!("{what}, named {how}: {e:#}"),
                        }
                    }
                }
                return Ok(());
            }
            let raw = stored.unwrap(skyward_crypto::keystore::Unwrap::Hardware(&service))?;
            println!("{} holds a key of {} bytes", key.display(), raw.len());
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Gatekeeper => {
            let (binder, hardware) = (skyward_binder::driver::Binder::open()?, skyward_binder::driver::Binder::hardware()?);
            let gatekeeper = skyward_crypto::gatekeeper::Gatekeeper::open(&binder, &hardware)?;
            println!("the credential service answers for {}", gatekeeper.serves()?);
            match gatekeeper.version() {
                Ok(Some(version)) => println!("it serves version {version} of that interface"),
                Ok(None) => println!("it numbers its version in its own name"),
                Err(e) => println!("it will not say which version it serves: {e:#}"),
            }
            // A credential belonging to no one, which the secure world
            // cannot recognise and counts against nobody. What comes back
            // says whether the service takes a check at all, apart from
            // whether it recognises what it is given.
            match gatekeeper.verify(NOBODY, &[], &[]) {
                Ok(_) => println!("it took a credential belonging to no one"),
                Err(e) => println!("asked about a credential belonging to no one it says: {e:#}"),
            }
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Weaver => {
            let binder = skyward_binder::driver::Binder::open()?;
            let c = skyward_crypto::weaver::Weaver::open(&binder)?.config()?;
            println!("the weaver has {} slots, keeps keys of {} bytes and values of {} bytes", c.slots, c.key_bytes, c.value_bytes);
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Data { close: true, .. } => {
            wipe::release_data()?;
            println!("the data partition is closed");
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Data { credential, close: false } => {
            use skyward_crypto::data;
            let binder = skyward_binder::driver::Binder::open()?;
            // A partition the phone's table has encrypted in no way opens
            // with no key service.
            // The key service may answer on the hardware binder, so the binder
            // it is reached through outlives the service.
            let hardware = match data::keyed()? {
                true => Some(skyward_binder::driver::Binder::hardware()?),
                false => None,
            };
            let service = match &hardware {
                Some(hardware) => Some(skyward_crypto::keymint::KeyMint::open(&binder, hardware)?),
                None => None,
            };
            let opening = data::open_without_credential(service.as_ref())?;
            match &opening.mounted {
                Some(mounted) => {
                    if let Some(checked) = &mounted.checked {
                        print!("{}", checked.said);
                        println!("the check of {} ended with {}", mounted.mapped.display(), checked.status);
                    }
                    println!("{} holds {} at {}", mounted.mapped.display(), mounted.filesystem, data::MOUNT);
                }
                None => println!("{} is mounted already", data::MOUNT),
            }
            let mut closed = opening.closed;
            // Only the owner is asked for their screen lock; another
            // user's own files stay closed.
            let asked = closed.iter().find(|c| c.user == 0).map(|c| c.user);
            if let (Some(credential), Some(user), Some(service)) = (&credential, asked, &service) {
                closed = data::unlock(service, &closed, user, credential.as_bytes())?;
            }
            for c in &closed {
                println!("user {}'s own files stay closed", c.user);
            }
            if closed.is_empty() {
                println!("every user's own files can be read");
            }
            Ok(())
        }
        #[cfg(target_os = "android")]
        Cmd::Ui { config, font, mono, dump } => {
            let cfg = DeviceConfig::load(&config)?;
            // An interactive recovery opens on its decrypt page, which is
            // also where a screen lock is answered before the other pages.
            // Fastboot, updates and rescue still choose their own page.
            let start = skyward_ui::app::Screen::Decrypt;
            // The programs the recovery service started for the phone's
            // keys are read from the partitions again, as it read them;
            // where they do not show, it started none.
            let mut programs = cfg.services.clone();
            match booted_slot().and_then(|slot| keys::found(slot, secure::libraries()?.as_deref())?.steps) {
                Ok(steps) => programs.extend(keys::programs(&steps)),
                Err(e) => eprintln!("the programs of the phone's keys are not known: {e:#}"),
            }
            ui::run(&cfg, &programs, &font, &mono, bcb::Request::default(), start, dump.as_deref())
        }
    }
}

fn booted_slot() -> Result<skyward_vab::Slot> {
    skyward_vab::current_slot()?.context("not an A/B device")
}

fn lp(super_dev: &Path, slot: Option<u32>) -> Result<()> {
    let slot = match slot {
        Some(n) => n,
        None => booted_slot()?.number(),
    };
    let md = skyward_lp::read(super_dev, slot)?;
    let g = md.geometry;
    println!("slot {slot}: version {}.{}, flags {:#x}", md.major_version, md.minor_version, md.header_flags);
    println!(
        "geometry: {} metadata slots of {} bytes, logical block {} bytes",
        g.metadata_slot_count, g.metadata_max_size, g.logical_block_size
    );
    for d in &md.damaged {
        println!("damaged: {d}");
    }
    for d in &md.block_devices {
        println!(
            "device {}: first sector {}, {} bytes, alignment {} offset {}",
            d.partition_name, d.first_logical_sector, d.size, d.alignment, d.alignment_offset
        );
    }
    for gr in &md.groups {
        println!("group {}: max {} bytes", gr.name, gr.maximum_size);
    }
    for p in &md.partitions {
        println!(
            "partition {} group {} attributes {:#x}, {} bytes",
            p.name, md.groups[p.group].name, p.attributes, p.bytes()
        );
        let mut start = 0;
        for e in &p.extents {
            let end = start + e.sectors() - 1;
            match *e {
                skyward_lp::Extent::Linear { device, sector, .. } => {
                    println!("  {start} .. {end} linear {} {sector}", md.block_devices[device].partition_name)
                }
                skyward_lp::Extent::Zero { .. } => println!("  {start} .. {end} zero"),
            }
            start = end + 1;
        }
    }
    Ok(())
}

/// The folders of the module sources the configuration lists, in the
/// order a module is looked for in them.
fn module_folders(cfg: &DeviceConfig) -> Result<Vec<PathBuf>> {
    cfg.modules.sources.iter().map(|s| skyward_modules::source_dir(s)).collect()
}

/// Load `names` from the module sources the configuration lists.
fn load_modules(cfg: &DeviceConfig, names: &[String]) -> Result<Vec<PathBuf>> {
    skyward_modules::load(&module_folders(cfg)?, names)
}

/// Start the recovery's own logd where it needs libraries of the installed
/// system, make the phone's firmware reachable to its drivers, mount the
/// partitions its own programs and drivers use where it mounts them, load
/// the configured kernel modules, hand the files the phone's init hands
/// over as it boots to their accounts, and start the phone's own programs,
/// read from the partitions just mounted: on the 13 Ultra, the touchscreen
/// driver and the touch processing. Of the programs the configuration
/// names, only those this phone's build of the hardware runs are started.
/// The programs that use the phone's keys come after them, as `found`
/// among the phone's partitions: where what the partitions say could not
/// be made out, the phone's devices are up before that is said.
#[cfg(target_os = "android")]
fn bring_up(cfg: &DeviceConfig, slot: skyward_vab::Slot, found: Result<keys::Found>) -> Result<()> {
    // The binder driver is a filesystem of its own on this kernel, and a
    // recovery runs no ueventd of the phone's own to mount it. The key
    // service, which opens the data partition, and the WLAN's supplicant
    // reach each other over the nodes it holds, so it is mounted here
    // before anything opens one.
    let binderfs = Path::new("/dev/binderfs");
    if !binderfs.join("binder").exists() {
        std::fs::create_dir_all(binderfs).with_context(|| format!("make {}", binderfs.display()))?;
        skyward_block::mount::mount(Path::new("binder"), binderfs, "binder", &[])?;
        skyward_sys::kmsg("binderfs is mounted on /dev/binderfs")?;
    }
    // The nodes binderfs makes are the driver's, and every program that
    // reaches a service opens one: the recovery's own init leaves them
    // root's alone, so they are opened to every program as the phone's init
    // opens the driver its kernel makes, and shown under the names the
    // programs ask for.
    for (made, asked) in [("binder", "/dev/binder"), ("hwbinder", "/dev/hwbinder"), ("vndbinder", "/dev/vndbinder")] {
        let node = binderfs.join(made);
        std::fs::set_permissions(&node, std::os::unix::fs::PermissionsExt::from_mode(0o666))
            .with_context(|| format!("open {} to every program", node.display()))?;
        let shown = Path::new(asked);
        if !shown.exists() {
            std::os::unix::fs::symlink(&node, shown).with_context(|| format!("point {asked} at {}", node.display()))?;
        }
    }
    let nodes = skyward_sys::ueventd::apply()?;
    skyward_sys::kmsg(&format!("{nodes} device nodes given the owner their phone describes"))?;
    let props = skyward_info::installed_props(slot)?;
    adopt_installed_version(&props)?;
    // Without logd the phone's own programs still run, and only what they
    // log is lost, so why it did not start goes to the kernel log.
    if let Some(logd) = &cfg.logd
        && let Err(e) = start_logd(logd)
    {
        skyward_sys::kmsg(&format!("logd not started: {e:#}"))?;
    }
    let services: Vec<Started> = cfg.services.iter().filter(|s| s.runs_on(&props)).cloned().map(Started::from).collect();
    // The drivers ask for their firmware by name, and the kernel looks only
    // in folders of its own unless told to pass on what it does not find
    // there to ueventd, which looks in the recovery's firmware folders.
    std::fs::write(FIRMWARE_FALLBACK, "1").with_context(|| format!("write 1 to {FIRMWARE_FALLBACK}"))?;
    if let Some(firmware) = &cfg.firmware {
        mount_firmware(&firmware.partition)?;
    }
    for name in &cfg.partitions.mounted {
        let at = skyward_block::fstab::mount(name)?;
        skyward_sys::kmsg(&format!("{name} is mounted on {}", at.display()))?;
    }
    // The configured modules are for devices the recovery can do without
    // — an exFAT USB drive, say — where the key services below are what
    // opens the data partition. A module built for another kernel than
    // the base image's is refused by this one, and that refusal must not
    // take the key services down with it: on thyme an A11 base kernel
    // under an A13 vendor refused exfat, the bring-up stopped there, no
    // keystore2 compat was started, and decryption fell back to the
    // older key service directly, which refused to renew the metadata
    // key. Each module is tried on its own and a refusal is logged.
    for name in &cfg.modules.load {
        match load_modules(cfg, std::slice::from_ref(name)) {
            Ok(paths) => {
                for path in paths {
                    skyward_sys::kmsg(&format!("loaded {}", path.display()))?;
                }
            }
            Err(e) => {
                skyward_sys::kmsg(&format!("the {name} module is not loaded, and the recovery goes on without it: {e:#}"))?;
            }
        }
    }
    if !cfg.owners.is_empty() {
        match hand_over(&cfg.owners) {
            Ok(handed) => {
                skyward_sys::kmsg(&format!("{handed} of the phone's own files handed to the accounts its init gives them"))?;
            }
            Err(e) => {
                skyward_sys::kmsg(&format!("the phone's own files are not handed over, and the recovery goes on: {e:#}"))?;
            }
        }
    }
    // What the phone describes is known wherever its partitions could be
    // read at all; what they say of its keys may still not be.
    let (described, found) = match found {
        Ok(found) => (found.described, found.steps),
        Err(e) => (Vec::new(), Err(e)),
    };
    // What either service directory has to know of, it has to know before
    // anything registers with it, so both are told of the configuration's
    // programs and of those that use the phone's keys together.
    let key_programs = found.as_deref().map(keys::programs).unwrap_or_default();
    let programs = || services.iter().map(|p| &p.service).chain(&key_programs);
    let hardware: Vec<String> = programs().filter_map(|s| s.ready_hardware_service.clone()).collect();
    if !hardware.is_empty() {
        secure::prepare_hardware_directory(&hardware)?;
        skyward_sys::kmsg("the directory for the phone's hardware services can run")?;
    }
    // A program that registers with the service directory needs the
    // directory to know the phone describes what it registers, and so does
    // the secure element service where the recovery serves it. The WLAN's
    // supplicant registers whenever the WLAN is turned on, and the
    // directory can no longer start again by then: the key service
    // registers with it below, and nothing would register that again.
    let mut registering: Vec<String> = programs().flat_map(|s| s.ready_service.iter().chain(&s.registers).cloned()).collect();
    if found.as_deref().is_ok_and(keys::serves_elements) {
        registering.push(skyward_omapi::SERVICE.to_string());
    }
    registering.extend(cfg.wlan.iter().map(|w| w.service.clone()));
    // A program may register more than the recovery waits for, as the
    // WLAN's supplicant registers its maker's own service beside
    // Android's, and ends where the directory turns one of them away. So
    // the directory is told of all the phone describes, as the phone's
    // own is.
    let mut told = registering.clone();
    told.extend(described.into_iter().filter(|name| !registering.contains(name)));
    if !told.is_empty() {
        // The descriptions are written before the directory starts, so it
        // reads them as it comes up and never has to start again to see
        // them; a directory an earlier run left running is asked instead.
        secure::publish_descriptions(&told)?;
        secure::start_service_directory()?;
        skyward_sys::kmsg(&format!("the service directory is told of {} of the phone's own services", told.len()))?;
    }
    let libraries = secure::libraries()?;
    if let Some(dir) = &libraries {
        skyward_sys::kmsg(&format!("the phone's own libraries are at {}", dir.display()))?;
    }
    services::start(&services, libraries.as_deref())?;
    let steps = found.context("make out from the phone's partitions how its keys are used")?;
    for line in keys::describe(&steps) {
        skyward_sys::kmsg(&format!("for the phone's keys: {}", line.replace("\n  ", ", ")))?;
    }
    keys::start(&steps, &module_folders(cfg)?)?;
    agree_on_the_notes_key(&registering)
}

/// How long a file handed over may take to be there once the modules are
/// loaded: a driver makes its files as it takes its device up, and ueventd
/// makes the device's node once the kernel has told it of the device,
/// either of which may come after the load of the module returns.
#[cfg(target_os = "android")]
const FILES_MADE: std::time::Duration = std::time::Duration::from_secs(5);

/// Give each file the phone's own init hands over as it boots to the
/// account it names, with the mode it gives, as its chown and chmod lines
/// do. The files are the ones the modules just loaded make, which the
/// phone's own programs open as those accounts; one not there yet is
/// waited for.
#[cfg(target_os = "android")]
fn hand_over(owners: &[skyward_config::Owners]) -> Result<usize> {
    use skyward_sys::ueventd;
    use std::os::unix::fs::PermissionsExt;
    let known = ueventd::accounts(&ueventd::PASSWD_FILES.iter().chain(&ueventd::GROUP_FILES).copied().collect::<Vec<_>>());
    let id = |name: &str| ueventd::account(&known, name).with_context(|| format!("the phone has no account named {name}"));
    let mut handed = 0;
    for run in owners {
        let (uid, gid) = (id(&run.user)?, id(&run.group)?);
        for path in &run.paths {
            skyward_sys::wait_file(Path::new(path), FILES_MADE).context("wait for a file the modules just loaded make")?;
            std::os::unix::fs::chown(path, Some(uid), Some(gid)).with_context(|| format!("give {path} to {}:{}", run.user, run.group))?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(run.mode))
                .with_context(|| format!("give {path} the mode {:o}", run.mode))?;
            handed += 1;
        }
    }
    Ok(handed)
}

/// The folder the recovery's own programs load their libraries from.
#[cfg(target_os = "android")]
const RECOVERY_LIBRARIES: &str = "/system/lib64";

/// How long logd may take to say it is ready once started.
#[cfg(target_os = "android")]
const LOGD_READY: std::time::Duration = std::time::Duration::from_secs(5);

/// Give the recovery's own logd the libraries of the installed system it
/// loads, and start it at once rather than on init's next try, so that it
/// keeps what the phone's own programs log from their start. Each library
/// is copied beside the recovery's own under a name of its own and then
/// renamed into place, so a logd an earlier run of the recovery service
/// started keeps the copy it has open.
#[cfg(target_os = "android")]
fn start_logd(logd: &skyward_config::Logd) -> Result<()> {
    for library in &logd.libraries {
        services::place(Path::new(library), Path::new(RECOVERY_LIBRARIES))?;
    }
    skyward_sys::set_prop("ctl.start", "logd")?;
    skyward_sys::wait_prop("logd.ready", "true", LOGD_READY)?;
    skyward_sys::kmsg(&format!("logd runs with {} libraries of the installed system", logd.libraries.len()))
}

/// Have the parts of the secure world that keep keys agree on the key they
/// sign their notes with, where the phone has any that do. Android's key
/// service has them agree as the phone starts; until they have, the
/// credential service cannot write a note the key service will take, and
/// the keys the phone guards behind a screen lock stay unusable.
#[cfg(target_os = "android")]
fn agree_on_the_notes_key(registered: &[String]) -> Result<()> {
    let interface = format!("{}/", skyward_crypto::sharedsecret::INTERFACE);
    let names: Vec<String> = registered.iter().filter(|n| n.starts_with(&interface)).cloned().collect();
    if names.is_empty() {
        return Ok(());
    }
    let binder = skyward_binder::driver::Binder::open()?;
    let agreed = skyward_crypto::sharedsecret::agree(&binder, &names)?;
    skyward_sys::kmsg(&format!("{agreed} of the secure world agreed on the key it signs its notes with"))
}

/// A slot of the credential service that belongs to no user, which the
/// phone numbers its own from nothing upwards.
#[cfg(target_os = "android")]
const NOBODY: u32 = u32::MAX;

/// The switch that has the kernel pass the firmware requests it cannot
/// answer itself on to ueventd.
#[cfg(target_os = "android")]
const FIRMWARE_FALLBACK: &str = "/proc/sys/kernel/firmware_config/force_sysfs_fallback";

/// Where the firmware partition is shown as well: the recovery's own
/// ueventd looks in the image folder inside it.
#[cfg(target_os = "android")]
const FIRMWARE_SHOWN: &str = "/firmware";

/// Mount the partition holding the firmware images where and as the
/// phone's own table mounts it, which is where the loaders of the secure
/// world's apps look for theirs, and show it where the recovery's ueventd
/// looks for the rest. Both stay when the recovery service starts again.
#[cfg(target_os = "android")]
fn mount_firmware(partition: &str) -> Result<()> {
    let shown = Path::new(FIRMWARE_SHOWN);
    if skyward_block::mount::is_mount_point(shown)? {
        return Ok(());
    }
    let at = skyward_block::fstab::mount(partition)?;
    std::fs::create_dir_all(shown).with_context(|| format!("make {}", shown.display()))?;
    skyward_block::mount::bind(&at, shown)?;
    skyward_sys::kmsg(&format!("{partition} is mounted on {}, shown at {}", at.display(), shown.display()))
}

/// What the phone's own secure services read to tell the secure world which
/// build is running: the system's version and patch level, and the vendor
/// partition's patch level. A recovery image carries its own, older build's
/// values; the secure world then sees keys the installed system made as
/// made under a build it does not know, and refuses them. The recovery's
/// property files leave these out so that they can be set here instead.
#[cfg(target_os = "android")]
const BUILD_VERSION: [&str; 3] = ["ro.build.version.release", "ro.build.version.security_patch", "ro.vendor.build.security_patch"];

/// Set each of [`BUILD_VERSION`] to the installed system's value. An earlier
/// run of the recovery service may have set it already, and init sets such
/// a property only once.
///
/// Whether each could be set is told apart, as the two answers differ in
/// what they cost: one the recovery's own init has already set is left
/// alone, one init refuses is only worth a note in the kernel log. The
/// secure world reads these to tell which build's keys it is asked for, so
/// a refusal may cost the data partition's keys where a recovery starts
/// from memory and init already read the file the ramdisk carries; but
/// nothing else of what follows needs them, and giving up here would leave
/// the recovery without its partitions, its keys' services or the WLAN's
/// own daemon. So a refusal is reported and the rest still comes up.
#[cfg(target_os = "android")]
fn adopt_installed_version(props: &std::collections::HashMap<String, String>) -> Result<()> {
    for name in BUILD_VERSION {
        let value = props.get(name).with_context(|| format!("the installed system says no {name}"))?;
        if skyward_sys::prop(name).as_ref() == Some(value) {
            skyward_sys::kmsg(&format!("{name} is the installed system's {value}"))?;
        } else if let Err(e) = skyward_sys::set_prop(name, value) {
            skyward_sys::kmsg(&format!("{name} stays {}, not the installed system's {value}: {e:#}", skyward_sys::prop(name).as_deref().unwrap_or("unset")))?;
        } else {
            skyward_sys::kmsg(&format!("{name} is the installed system's {value}"))?;
        }
    }
    Ok(())
}

/// The recovery service. Its own folder is made and its log kept there from
/// the start, and adb comes up first so a failure later on can be
/// inspected, file transfer joining it
/// once the screen starts; then the boot request in misc is read. A
/// request whose work
/// goes on stays in misc until the work is done; any other is cleared at
/// once, so that any reboot from here boots the system. Failures go to the
/// kernel log and still end the process, which init then starts again.
/// Rebuild a boot image around the kernel a KernelPatch package patched:
/// the donor's ramdisk and header stay, so a normal start still goes into
/// the system and the key that asks for the recovery still reaches it, and
/// the image is footed again as the packer feet one.
#[cfg(target_os = "android")]
fn kpatch(boot: &Path, kernel: &Path, out: &Path) -> Result<()> {
    // The partition is read and written as streams, and only what the image,
    // its vbmeta image and its footer carry is written: a package's own
    // folder holds the partition's image beside what it unpacked, and one
    // the size of the whole partition leaves no room there for the rebuilt
    // image.
    let size = usize::try_from(skyward_block::size_bytes(boot)?).context("boot partition size")?;
    let mut donor = std::fs::File::open(boot).with_context(|| format!("open {}", boot.display()))?;
    let mut patched = std::fs::File::open(kernel).with_context(|| format!("open {}", kernel.display()))?;
    let len = patched.metadata().with_context(|| format!("size of {}", kernel.display()))?.len();
    // Opened to read as well as write: the digest that goes into the vbmeta
    // image is taken by reading the image back out of the file just written,
    // and a file opened only to write cannot be read, which the read fails
    // on with EBADF. `File::create` opens it to write alone, so it is not
    // what this needs.
    let mut written = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(out)
        .with_context(|| format!("make {}", out.display()))?;
    skyward_bootimg::refit_kernel_into(&mut written, &mut donor, &mut patched, len, "boot", size)
        .with_context(|| format!("rebuild {} around {}", boot.display(), kernel.display()))?;
    written.sync_all().with_context(|| format!("settle {}", out.display()))?;
    println!("patched boot image written to {}", out.display());
    Ok(())
}

/// Strip the kernel patch image a KernelPatch package embedded, keeping the
/// recovery: the kernel goes back to what it was before the image was put
/// in, the ramdisk the recovery stands in and the header that reaches it
/// stay as they are, and the image is footed again as a permanent install
/// feet one.
///
/// A manager's own uninstall is not this. Those save the boot image they
/// find before they patch the kernel and put it back when they are told to
/// uninstall, so on a phone whose recovery was made permanent after that
/// save the image they write back carries the phone's own ramdisk: the
/// system starts and the key that asks for the recovery reaches MIUI's.
/// Nothing here reads or writes what a manager keeps; it works from the
/// partition as it stands.
#[cfg(target_os = "android")]
fn unpatch(boot: Option<&Path>, out: Option<&Path>) -> Result<()> {
    use std::io::Seek;

    let slot = booted_slot()?;
    let boot = boot.map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(format!("/dev/block/by-name/boot{}", slot.suffix())));
    if !boot.exists() {
        return Err(anyhow!("no boot partition at {}", boot.display()));
    }
    let size = usize::try_from(skyward_block::size_bytes(&boot)?).context("boot partition size")?;
    // A folder of its own, emptied first: what an interrupted run left behind
    // is a kernel from another boot image, and the strip below would take it
    // for this one's.
    let work = Path::new("/tmp/skyward-unpatch");
    if work.exists() {
        std::fs::remove_dir_all(work).with_context(|| format!("clear {}", work.display()))?;
    }
    std::fs::create_dir_all(work).with_context(|| format!("make {}", work.display()))?;
    let tool = work.join("kptools");
    let from = Path::new("/").join(ramdisk::KPATCH_TOOLS[0]);
    std::fs::copy(&from, &tool).with_context(|| format!("copy {}", from.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).with_context(|| format!("open {} to the run", tool.display()))?;
    }
    // kptools reads a file, not a partition: the partition's image is taken
    // whole first, as the package's own script takes it.
    let image = work.join("boot.img");
    {
        let mut source = std::fs::File::open(&boot).with_context(|| format!("open {}", boot.display()))?;
        let mut onto = std::fs::File::create(&image).with_context(|| format!("make {}", image.display()))?;
        std::io::copy(&mut source, &mut onto).with_context(|| format!("read {}", boot.display()))?;
        onto.sync_all().with_context(|| format!("settle {}", image.display()))?;
    }
    kp_tool(work, &tool, &["unpack", "boot.img"])?;
    let kernel = work.join("kernel");
    anyhow::ensure!(kernel.is_file(), "the boot image holds no kernel");
    let listed = kp_tool(work, &tool, &["-i", "kernel", "-l"])?;
    if !listed.contains("patched=true") {
        println!("{} carries no KernelPatch image; nothing to strip", boot.display());
        let _ = std::fs::remove_dir_all(work);
        return Ok(());
    }
    // The tool writes the stripped kernel beside the one it read, so the
    // patched one keeps its name until the strip is known to have worked.
    let patched = work.join("kernel.patched");
    std::fs::rename(&kernel, &patched).with_context(|| format!("set {} aside", kernel.display()))?;
    kp_tool(work, &tool, &["-u", "-i", "kernel.patched", "-o", "kernel"])?;
    let after = kp_tool(work, &tool, &["-i", "kernel", "-l"])?;
    anyhow::ensure!(after.contains("patched=false"), "the kernel still reads as patched: {}", after.trim());

    // The boot image is rebuilt around the stripped kernel from the
    // partition's own, so the ramdisk and the header stay and only the
    // kernel changes: a normal start still goes into the system, and the key
    // that asks for the recovery still reaches it.
    let built = work.join("new-boot.img");
    {
        let mut donor = std::fs::File::open(&boot).with_context(|| format!("open {}", boot.display()))?;
        let mut stripped = std::fs::File::open(&kernel).with_context(|| format!("open {}", kernel.display()))?;
        let len = stripped.metadata().with_context(|| format!("size of {}", kernel.display()))?.len();
        let mut written = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&built)
            .with_context(|| format!("make {}", built.display()))?;
        skyward_bootimg::refit_kernel_into(&mut written, &mut donor, &mut stripped, len, "boot", size)
            .with_context(|| format!("rebuild {} around the stripped kernel", boot.display()))?;
        written.sync_all().with_context(|| format!("settle {}", built.display()))?;
    }
    match out {
        // Written where asked: what a check on a computer wants, and what a
        // flash from one takes.
        Some(out) => {
            std::fs::copy(&built, out).with_context(|| format!("write {}", out.display()))?;
            println!("stripped boot image written to {}", out.display());
        }
        None => {
            let mut built = std::fs::File::open(&built).with_context(|| format!("open {}", built.display()))?;
            let mut onto = std::fs::OpenOptions::new().write(true).open(&boot).with_context(|| format!("open {} to write", boot.display()))?;
            onto.rewind().with_context(|| format!("rewind {}", boot.display()))?;
            std::io::copy(&mut built, &mut onto).with_context(|| format!("write {}", boot.display()))?;
            onto.sync_all().with_context(|| format!("settle {}", boot.display()))?;
            println!("{} no longer carries a KernelPatch image; the ramdisk, and the recovery in it, stay", boot.display());
        }
    }
    let _ = std::fs::remove_dir_all(work);
    Ok(())
}

/// Run a KernelPatch tool in `work`, handing back what it said; one that
/// ends in failure is an error carrying its words, as the package's script
/// treats it.
#[cfg(target_os = "android")]
fn kp_tool(work: &Path, tool: &Path, args: &[&str]) -> Result<String> {
    let run = std::process::Command::new(tool)
        .args(args)
        .current_dir(work)
        .output()
        .with_context(|| format!("run {} {}", tool.display(), args.join(" ")))?;
    let said = format!("{}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
    if !run.status.success() {
        return Err(anyhow!("{} {} ended {}: {}", tool.display(), args.join(" "), run.status, said.trim()));
    }
    Ok(said)
}

fn recovery() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let run = || -> Result<()> {
        // Open to the programs the recovery runs as other users, the
        // supplicant among them, whatever the umask.
        std::fs::create_dir_all(skyward_sys::RUN).with_context(|| format!("make {}", skyward_sys::RUN))?;
        std::fs::set_permissions(skyward_sys::RUN, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("open {} to the recovery's other users", skyward_sys::RUN))?;
        skyward_sys::keep_log(Path::new(skyward_sys::LOG))?;
        // On a stock base the policy in the ramdisk is the phone's own,
        // written for its own recovery, and this recovery does far more
        // than that one: it mounts the slot's partitions, loads modules,
        // starts the phone's programs as their own users and drives the
        // panel itself. A third-party base carries a policy with the
        // recovery's domain permissive, which is how the same build lit
        // the screen there. Ask for permissive here, as that base's init
        // leaves it, and say in the log whether the policy allowed it:
        // refused, the denials that follow in the kernel log name what
        // the stock policy still bars.
        match std::fs::write("/sys/fs/selinux/enforce", "0") {
            Ok(()) => skyward_sys::kmsg("selinux is permissive for this recovery start")?,
            Err(e) => skyward_sys::kmsg(&format!("selinux stays enforcing: {e}"))?,
        }
        // A recovery keeps no debugger for the phone's programs: one that is
        // killed by a signal leaves no word of where it died. The kernel
        // writes the faulting address and the name of the file it lies in
        // for an unhandled signal when this is on — the one record that tells
        // a program that died in its own code from one that died in a
        // library its build does not match (thyme, 2026-12-19: qseecomd and
        // the hardware directory ending at once with nothing said but
        // warnings from the loader). Kernels without the file are left as
        // they are.
        if std::fs::write("/proc/sys/debug/exception-trace", "1").is_ok() {
            skyward_sys::kmsg("the kernel prints the place a program killed by a signal died at")?;
        }
        // The panel is lit before anything that can wait: the phone's own
        // recovery script writes the backlight on init where it is read,
        // and a start that then waits on a partition or a service with
        // the panel dark is told from a start that never came up only by
        // the computer finding adbd. A node that is not there is the
        // pages' to report, as before.
        if let Ok(dirs) = std::fs::read_dir("/sys/class/backlight") {
            for dir in dirs.flatten() {
                let _ = std::fs::write(dir.path().join("brightness"), "200");
            }
        }
        // A recovery that ended with a function of its own in the port took
        // the port with it; going through "none" takes that function off.
        // The port is not always answerable here: it may already rest at
        // "none", which is what the wait asks for, or the state may not move
        // at all. The screen and the keys work without it, and adbd is told
        // to come up below anyway, so a port that does not settle goes to the
        // kernel log instead of ending the recovery: ending it has init start
        // the recovery again, and the screen goes back to the splash, which
        // looks like the phone restarting on its own.
        if skyward_sys::prop("sys.usb.state").is_some_and(|s| s != "adb") {
            match skyward_sys::usb::set("none", std::time::Duration::from_secs(5)) {
                Ok(()) => {}
                Err(e) => skyward_sys::kmsg(&format!("the port is not taken to none: {e:#}"))?,
            }
        }
        skyward_sys::set_prop("sys.usb.config", "adb")?;
        let misc = bcb::misc();
        let message = bcb::read(&misc)?;
        let request = message.request();
        if !request.work.lasts() {
            bcb::clear(&misc)?;
        }
        let cfg = DeviceConfig::load(Path::new("/").join(ramdisk::CONFIG))?;
        skyward_sys::kmsg(&format!(
            "{} {} recovery up, misc command {:?} args {:?}, asking for {:?}",
            cfg.device.codename,
            skyward_info::VERSION,
            message.command,
            message.args,
            request.work
        ))?;
        if !request.unknown.is_empty() {
            skyward_sys::kmsg(&format!("misc arguments this recovery does not know: {:?}", request.unknown))?;
        }
        if request.work == bcb::Work::Exit {
            return skyward_sys::power(if request.shutdown_after { Power::Off } else { Power::System });
        }
        // An update the system asked for starts counting its starts in misc,
        // as Android's own recovery counts them, so that one a restart cuts
        // off is taken up again as a retry; one that follows the kernel
        // stopping is not started at all.
        #[cfg(target_os = "android")]
        if let bcb::Work::Update(update) = &request.work
            && update.retry == 0
            && !ui::panicked()
        {
            bcb::write(&misc, &message.with_retry(1))?;
        }
        // The kernel starts the clock from the RTC, days after 1970 on these
        // phones; the screen and the files written still work without the
        // real time, so a failure goes to the kernel log.
        #[cfg(target_os = "android")]
        match skyward_sys::clock::set_from_rtc() {
            Ok(ms) => skyward_sys::kmsg(&format!("clock set to {} ms from the RTC and persist", ms))?,
            Err(e) => skyward_sys::kmsg(&format!("clock not set: {e:#}"))?,
        }
        // The kernel starts every core at its top frequency, and keeps idle
        // ones from powering down, until the phone's own system boots and
        // changes that; left so, the phone drains its battery with the
        // screen off. The recovery works either way, so a failure goes to
        // the kernel log.
        #[cfg(target_os = "android")]
        match skyward_sys::cpu::run_as_system() {
            Ok(done) => skyward_sys::kmsg(&format!("the CPUs run as the system runs them: {}", done.join(", ")))?,
            Err(e) => skyward_sys::kmsg(&format!("the CPUs run as the kernel started them: {e:#}"))?,
        }
        #[cfg(target_os = "android")]
        {
            use skyward_ui::app::Screen;
            // fastbootd rewrites super, which it cannot do while the slot's
            // partitions are mapped and mounted, so fastboot runs without
            // them and without what runs from them. So does work on whole
            // partitions the system asks for, as in Android's own recovery:
            // erasing them, which may take super with them, and undoing
            // shared blocks, which writes to the slot's own.
            let mut programs = cfg.services.clone();
            if !matches!(request.work, bcb::Work::Fastboot | bcb::Work::WipeAb { .. } | bcb::Work::UnshareBlocks) {
                // The pages come after this, so a start that waits here
                // is a dark panel with adbd up; the log says it reached
                // here, and the next line says it got through.
                skyward_sys::kmsg("mounting the slot's partitions and bringing its programs up")?;
                programs.extend(prepare(&cfg, booted_slot()?)?);
                skyward_sys::kmsg("the slot's partitions and programs are up, opening the pages")?;
            }
            let root = Path::new("/");
            // A normal recovery start opens its data partition on the decrypt
            // page; a screen lock is answered before the other pages are used.
            // Work requested through misc can still put its own page in front.
            ui::run(&cfg, &programs, &root.join(ramdisk::FONT), &root.join(ramdisk::MONO), request, Screen::Decrypt, None)
        }
        #[cfg(not(target_os = "android"))]
        {
            anyhow::bail!("the recovery service runs only on Android")
        }
    };
    run().inspect_err(|e| {
        let _ = skyward_sys::kmsg(&format!("recovery failed: {e:#}"));
    })
}

/// Map and mount the slot's partitions from super, then bring up what runs
/// from them, and give the programs the partitions name for the phone's
/// keys, which the recovery keeps running from then on. Recovery has to
/// stay usable when super cannot be mounted, as after it is wiped, so the
/// reason goes to the kernel log instead.
#[cfg(target_os = "android")]
fn prepare(cfg: &DeviceConfig, slot: skyward_vab::Slot) -> Result<Vec<skyward_config::Service>> {
    match skyward_vab::mount_partitions(slot) {
        Ok(mounts) => {
            for d in &mounts.damaged {
                skyward_sys::kmsg(&format!("super: {d}"))?;
            }
            for m in &mounts.partitions {
                skyward_sys::kmsg(&format!("mounted {} on {} ({})", m.partition, m.mount_point.display(), m.filesystem))?;
            }
            let found = secure::libraries().and_then(|libraries| keys::found(slot, libraries.as_deref()));
            let steps = found.as_ref().ok().and_then(|found| found.steps.as_deref().ok());
            let programs = steps.map(keys::programs).unwrap_or_default();
            // Without them the screen still shows and the keys still work,
            // so this reason goes to the kernel log as well.
            if let Err(e) = bring_up(cfg, slot, found) {
                skyward_sys::kmsg(&format!("devices not brought up: {e:#}"))?;
            }
            Ok(programs)
        }
        Err(e) => {
            skyward_sys::kmsg(&format!("partitions not mounted: {e:#}"))?;
            Ok(Vec::new())
        }
    }
}

fn info(config: &str) -> Result<()> {
    let cfg = DeviceConfig::load(config)?;
    let i = skyward_info::collect(&cfg)?;
    println!("model         = {} ({})", i.model, i.codename);
    println!("soc           = {:?}", i.soc);
    println!("cpu           = {:?}", i.cpu);
    println!("ram           = {:?} KiB", i.ram_kib);
    println!("panel         = {:?}", i.panel);
    println!("screen        = {:?} in", i.screen);
    println!("os_version    = {:?}", i.os_version);
    println!("android       = {:?}", i.android);
    println!("patch         = {:?}", i.security_patch);
    println!("kernel        = {:?}", i.kernel);
    println!("storage       = {:?}", i.storage);
    println!("battery       = {:?}", i.battery);
    println!("boot          = {:?}", i.boot);
    println!("recovery      = {}", skyward_info::VERSION);
    match i.slot {
        Some(s) => println!("current_slot  = {}", s.suffix()),
        None => println!("current_slot  = (not A/B)"),
    }
    let snap = i.snapshot;
    println!("snapshot      = {snap:?}");
    match snap {
        SnapshotState::None => {}
        SnapshotState::Unknown => println!("  -> /metadata is not mounted; dynamic-partition writes stay refused"),
        _ => println!("  -> dynamic-partition writes are refused while a snapshot is outstanding"),
    }
    let parts = skyward_block::list_by_name(skyward_block::BY_NAME)?;
    println!("partitions    = {} under {}", parts.len(), skyward_block::BY_NAME);
    Ok(())
}

fn identify(path: &Path) -> Result<()> {
    use skyward_install::package::{self, Package};
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    match package::identify(std::io::BufReader::new(file))? {
        Package::Update(u) => {
            println!("an A/B update to {}", u.version().unwrap_or("an unnamed version"));
            println!("payload.bin at byte {}, {} bytes", u.payload_offset, u.payload_size);
            for key in ["ota-type", "pre-device", "post-build", "post-timestamp", "post-security-patch-level", "pre-build"] {
                if let Some(v) = u.metadata.get(key) {
                    println!("{key:<26} {v}");
                }
            }
            if u.wipes() {
                println!("all user data is erased once it is in, after the user agrees");
            }
        }
        Package::Image(image) => {
            let how = if image.layout.sparse { ", in the sparse format" } else { "" };
            println!("an image of {:?}, {} bytes in its partition{how}", image.kind, image.layout.size);
            #[cfg(target_os = "android")]
            {
                use skyward_install::image::{named, targets};
                let name = path.file_name().and_then(|name| name.to_str()).map(named);
                let logical = skyward_vab::slot_names(booted_slot()?)?;
                for target in targets(image.kind, name, Path::new(skyward_block::BY_NAME), &logical)? {
                    println!("for {}, {:?}", target.name, target.place);
                }
            }
        }
        Package::Script => println!("a zip that installs itself with a script"),
        Package::Unknown => println!("nothing this recovery installs"),
    }
    Ok(())
}

fn slot() -> Result<()> {
    match skyward_vab::current_slot()? {
        Some(s) => println!("{}", s.suffix()),
        None => println!("(not A/B)"),
    }
    #[cfg(target_os = "android")]
    {
        use skyward_vab::boot::BootControl;
        let (binder, hardware) = (skyward_binder::driver::Binder::open()?, skyward_binder::driver::Binder::hardware()?);
        let opened = BootControl::open(&binder, &hardware);
        match opened {
            Ok(control) => {
                let slots = control.slots()?;
                println!("next {}", slots.active.suffix());
                for slot in [skyward_vab::Slot::A, skyward_vab::Slot::B] {
                    let k = slot.number() as usize;
                    println!("{} bootable {} successful {}", slot.suffix(), slots.bootable[k], slots.successful[k]);
                }
                println!("update {:?}", control.merge_status()?);
            }
            Err(e) => println!("{e:#}"),
        }
    }
    Ok(())
}

fn update() -> Result<()> {
    let slot = booted_slot()?;
    println!("standing {:?}", skyward_vab::standing(slot)?);
    for kind in ["snapshot", "snapshot-merge", "user"] {
        println!("target {kind} {:?}", skyward_block::dm::target_version(kind)?);
    }
    let Some(snaps) = skyward_vab::snapshots::Snapshots::lock(false)? else {
        println!("no update was ever applied");
        return Ok(());
    };
    let u = snaps.update()?;
    println!("state {:?} phase {:?} failure {:?}", snaps.state()?, u.merge_phase, u.merge_failure_code);
    println!("snapuserd {} userspace {} allocated {} total {} metadata {}", u.using_snapuserd, u.userspace_snapshots, u.sectors_allocated, u.total_sectors, u.metadata_sectors);
    println!("from {:?}, {:?} for {}, built {:?}", snaps.source()?, snaps.side(slot)?, slot.suffix(), u.source_build_fingerprint);
    println!("needed {}", snaps.needed(slot)?);
    for name in snaps.list()? {
        let s = snaps.status(&name)?;
        println!(
            "{name}: {:?} device {} snapshot {} cow {} + {} allocated {} metadata {} snapuserd {} old {}",
            s.part_state()?,
            s.device_size,
            s.snapshot_size,
            s.cow_partition_size,
            s.cow_file_size,
            s.sectors_allocated,
            s.metadata_sectors,
            s.using_snapuserd,
            s.old_partition_size
        );
        for dev in [name.clone(), format!("{name}-base"), format!("{name}-cow"), format!("{name}-cow-img")] {
            if skyward_block::dm::status(&dev)?.is_some() {
                for line in skyward_block::dm::table_status(&dev)? {
                    println!("  {dev}: {} {}+{} {}", line.kind, line.start, line.sectors, line.text);
                }
            }
        }
    }
    Ok(())
}

fn modules(source: &str) -> Result<()> {
    let graph = skyward_modules::parse_dep(source)?;
    let order = graph.load_order(&[]);
    println!("{} modules in dependency order", order.len());
    for m in &order {
        println!("  {m}");
    }
    Ok(())
}
