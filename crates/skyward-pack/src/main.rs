use anyhow::{ensure, Context, Result};
use clap::{Parser, Subcommand};
use sha2::{Digest, Sha256};
use skyward_config::ramdisk as paths;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

mod avb;
mod described;

use skyward_bootimg::{BootImage, Compression, Ramdisk};

/// Builds Skyward recovery images from a device's own stock images.
#[derive(Parser)]
#[command(name = "skyward-pack")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print an image's header and the files in its ramdisk.
    List { image: PathBuf },
    /// Write one ramdisk file to stdout.
    Cat { image: PathBuf, path: String },
    /// Unpack and pack an image's ramdisk unchanged, to check that a rebuilt
    /// archive keeps every entry.
    Repack { image: PathBuf, out: PathBuf },
    /// Join a kernel and another image's ramdisk into one boot image.
    Boot {
        /// Image holding the kernel (the device's boot partition).
        #[arg(long)]
        kernel: PathBuf,
        /// Image holding the ramdisk.
        #[arg(long)]
        ramdisk: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Build a Skyward recovery image on top of the device's stock recovery:
    /// its init, adbd, SELinux policy and libraries stay, the recovery
    /// service becomes Skyward. The image fills the whole partition and ends
    /// in an unsigned AVB footer of its own.
    Recovery {
        /// The device's stock recovery image: the whole partition, as the
        /// phone or a full update package holds it, ending in its AVB footer.
        #[arg(long)]
        stock: PathBuf,
        /// Skyward built for the device (aarch64-linux-android).
        #[arg(long)]
        binary: PathBuf,
        /// The device configuration, devices/<codename>.toml.
        #[arg(long)]
        config: PathBuf,
        /// The UI typeface.
        #[arg(long)]
        font: PathBuf,
        /// The terminal's monospaced typeface.
        #[arg(long)]
        mono: PathBuf,
        /// The monospaced typeface's licence, which goes with it.
        #[arg(long)]
        mono_license: PathBuf,
        /// The Magisk installers the recovery carries, one for each branch
        /// the install page offers, in that order. Each is an apk, which the
        /// install engine runs as the zip it is. The count follows the
        /// branches the config carries, so a device with a larger boot
        /// partition can add one without changing this command's shape.
        #[arg(long = "magisk", num_args = paths::MAGISK.len(), required = true)]
        magisk: Vec<PathBuf>,
        /// The KernelPatch branch packages the recovery carries, one zip for
        /// each KernelPatch-family branch the install page offers, in
        /// [`paths::KPATCH`]'s order. Each is a zip whose script embeds a
        /// kernel patch image into the boot partition's kernel, which the
        /// install engine runs as it runs a Magisk apk's.
        #[arg(long = "kpatch", num_args = paths::KPATCH.len(), required = true)]
        kpatch: Vec<PathBuf>,
        /// The KernelPatch tools the scripts of [`KPATCH`] run, in
        /// [`paths::KPATCH_TOOLS`]'s order: the patcher and the kernel patch
        /// images, which the ramdisk carries beside the packages.
        #[arg(long = "kpatch-tools", num_args = paths::KPATCH_TOOLS.len(), required = true)]
        kpatch_tools: Vec<PathBuf>,
        /// The partition the image is for, named in its AVB footer. A phone
        /// whose recovery runs from its boot partition, as Android 11 phones
        /// do, takes `boot`.
        #[arg(long, default_value = "recovery")]
        partition: String,
        /// Build on a boot partition's image rather than a recovery
        /// partition's: the same ramdisk also starts the installed
        /// system, and the property policy is the one that keeps the
        /// recovery's properties out of that start. The recovery's own
        /// properties (`ro.secure=0` and its kin) go in the ramdisk's
        /// `prop.default` alone, the one file only a recovery start
        /// reads: a system start switches root to
        /// `first_stage_ramdisk` before any property is loaded and takes
        /// its properties from the system's own partitions, so nothing
        /// written here reaches it — provided the first stage is still
        /// there to switch to. This switch therefore refuses a ramdisk
        /// with no first stage (unless `--as-recovery` is making a
        /// temporary image of it), a partition other than `boot`, and
        /// the legacy third-party base, whose ramdisk has no first
        /// stage and whose property file is its own. A stock boot image
        /// packed for the `boot` partition without this switch is
        /// refused too: which policy its properties follow is said, not
        /// assumed. The build-version lines are left out either way,
        /// for the recovery to fill in from the installed system.
        #[arg(long)]
        as_boot: bool,
        /// A command line for the image's header, which the bootloader adds
        /// to the one it passes the kernel. Writing `androidboot.force_normal_boot=0`
        /// here asks the bootloader for the recovery, so a phone whose
        /// recovery shares its boot partition comes up in it without a
        /// request in misc. A bootloader that decides this itself, as
        /// Xiaomi's does, overrides it.
        #[arg(long)]
        cmdline: Option<String>,
        /// Drop the installed system's first stage from the ramdisk, so
        /// init reads the ramdisk as the recovery's own and runs the
        /// recovery whatever the bootloader was asked for. The phone then
        /// starts into the recovery every time, and the system is only
        /// reachable from it, so an image built this way is a temporary
        /// one and nothing else: it must be `--tight`, it may not
        /// `--embed` the environment a permanent install is made from,
        /// and it is marked `skyward.tempboot=1` in its header — added
        /// here when the command line given does not carry it — so the
        /// recovery knows the start is from memory. Flashing it would
        /// leave a phone that only ever starts into the recovery; the
        /// permanent form keeps the first stage and tells the starts
        /// apart with `--init-shim` instead.
        #[arg(long)]
        as_recovery: bool,
        /// A first-stage shim to stand where the ramdisk's `init` stands:
        /// a static aarch64 program that reads the start — the
        /// `skyward.tempboot` word, a recovery request in misc, the
        /// bootloader's own marks — and hands over to the stock
        /// `system/bin/init`, hiding `first_stage_ramdisk` first when
        /// the start is the recovery's, so stock init runs the recovery
        /// whatever `androidboot.force_normal_boot` says, and running it
        /// untouched, first stage and all, when the start is the
        /// system's. The stock init stays where it is; only the link
        /// naming it gives way. This is the permanent form of
        /// `--as-recovery` on a stock base, and it asks for `--as-boot`
        /// and a first stage to hide or keep. The packer checks the
        /// program is a static aarch64 ELF — it runs before any library
        /// is there to load — and nothing more: what the shim decides,
        /// and whether the phone's bootloader marks a recovery start
        /// the way it expects, is proven on the phone, not here.
        #[arg(long)]
        init_shim: Option<PathBuf>,
        /// Carry this recovery's own ramdisk inside the one built, gzipped,
        /// so that a start from memory can make itself permanent from
        /// inside: the recovery reads the phone's own boot image, puts this
        /// ramdisk in place of the one it holds, feet it again and writes it
        /// back, so the result is what a flash of the boot partition from a
        /// computer would leave, and the tempboot carries no second kernel.
        /// The ramdisk carried is the difference between this recovery's
        /// own and the stock boot image's: the environment the recovery
        /// boots under, which the permanent install puts into the ramdisk
        /// the phone's boot partition holds.
        #[arg(long)]
        embed: Option<PathBuf>,
        /// Write the vbmeta image and footer right behind the image rather
        /// than laid out over the whole partition: the file comes out only
        /// as large as the image needs, and `fastboot flash` and
        /// `fastboot boot` both take it as they are.
        #[arg(long)]
        tight: bool,
        /// LEGACY, kept as the fallback until the stock base is proven
        /// on the phone: build on a third-party recovery's own init and
        /// userspace rather than the stock boot image's, taking the
        /// ramdisk from the image named here and replacing only its
        /// recovery program with Skyward and adding Skyward's own files.
        /// The third-party init already tells a recovery start from a
        /// system start on a phone whose bootloader hands every start to
        /// the system, as Xiaomi's does on thyme, which is the one thing
        /// the stock base still owes a shim for. The direction is the
        /// stock firmware as the base and the third-party recovery as a
        /// reference only; this leg is deleted once the stock leg has
        /// passed on the phone, and nothing new is built on it.
        /// `--stock` still gives the kernel, the partition's size, the
        /// rollback index and the ramdisk the environment is told apart
        /// from.
        #[arg(long)]
        twrp_base: Option<PathBuf>,
        /// The stock image ends in no AVB footer, so neither its size nor
        /// its rollback index is read of one: a port ROM whose boot
        /// partition holds its own third-party recovery's image unfooted,
        /// the ROM's vbmeta turning verification off. The file's whole
        /// length stands for the partition's size and the rollback index
        /// is 0. A stock image that does end in a footer is refused under
        /// this switch, so an ordinary stock base cannot lose its
        /// rollback through it.
        #[arg(long)]
        no_vbmeta: bool,
        #[arg(long)]
        out: PathBuf,
    },
    /// Print the stock build a device's recovery is made on, as lines of
    /// name=value: its version, where its full update package is, the
    /// partition taken out of that package — the recovery's own, or the
    /// boot partition on a phone whose recovery runs from its ramdisk —
    /// that partition's SHA-256, and the Android generation group the
    /// build serves. Given somewhere to write it, also take that
    /// partition out of the package on its server, reading only what
    /// the partition takes, and write it there once its SHA-256 is that
    /// one.
    Stock {
        /// The device configuration, devices/<codename>.toml.
        #[arg(long)]
        config: PathBuf,
        /// Where to write the stock partition image.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Take what a device's own partitions say of the programs they carry
    /// out of its stock build's full update package on its server: the
    /// init scripts, the service descriptions, the accounts and the build
    /// properties of each partition that carries such programs, written
    /// under `out` as the partition and then the path in it. Only the
    /// parts of the package that hold these files are downloaded, each
    /// checked against the package's own sum of it.
    Described {
        /// The device configuration, devices/<codename>.toml.
        #[arg(long)]
        config: PathBuf,
        /// A partition to take them out of; vendor, odm and system_ext
        /// when none is named.
        #[arg(long = "partition")]
        partitions: Vec<String>,
        /// The folder to write the files under, which is not there yet.
        #[arg(long)]
        out: PathBuf,
    },
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::List { image } => list(&image),
        Cmd::Cat { image, path } => {
            let rd = Ramdisk::decode(&BootImage::read(&image)?.ramdisk)?;
            let e = rd.find(&path).with_context(|| format!("{path} is not in the ramdisk"))?;
            std::io::stdout().write_all(&e.data)?;
            Ok(())
        }
        Cmd::Repack { image, out } => {
            let mut img = BootImage::read(&image)?;
            let compression = Compression::of(&img.ramdisk);
            img.ramdisk = Ramdisk::decode(&img.ramdisk)?.encode_with(compression)?;
            write(&out, &img, &img.to_bytes()?)
        }
        Cmd::Boot { kernel, ramdisk, out } => {
            let mut img = BootImage::read(&ramdisk)?;
            img.kernel = BootImage::read(&kernel)?.kernel;
            write(&out, &img, &img.to_bytes()?)
        }
        Cmd::Recovery { stock, binary, config, font, mono, mono_license, magisk, kpatch, kpatch_tools, partition, as_boot, cmdline, as_recovery, init_shim, embed, tight, twrp_base, no_vbmeta, out } => {
            // The image whose ramdisk is the base: a third-party recovery's
            // own when one is named, the stock boot image otherwise.
            let base = twrp_base.as_ref().unwrap_or(&stock);
            let size = partition_size(&stock, no_vbmeta)?;
            let mut img = BootImage::read(base)?;
            // A start from memory runs the phone's own kernel, even under a
            // third-party ramdisk: the modules the phone's vendor partition
            // carries are built for that kernel, and one built for another
            // refuses every one of them with ENOEXEC, which leaves the WLAN
            // and exFAT with nothing to load.
            if twrp_base.is_some() {
                img.kernel = BootImage::read(&stock)?.kernel;
            }
            // The ramdisk is written back compressed the way the phone's own
            // kernel reads it: gzip on a 4.19 kernel that has no LZ4.
            let compression = Compression::of(&img.ramdisk);
            let mut rd = Ramdisk::decode(&img.ramdisk)?;
            if twrp_base.is_none() {
                pad_stock_sepolicy(&mut rd)?;
            }
            // A stock recovery ramdisk has no third-party tree; refuse to build
            // on top of another custom recovery, unless that tree is the very
            // base this build replaces the recovery of.
            if twrp_base.is_none()
                && let Some(e) = rd.entries.iter().find(|e| e.name == "FFiles" || e.name.starts_with("twres"))
            {
                anyhow::bail!("{} holds {}, which is not a stock recovery", stock.display(), e.name);
            }
            // Which shape of image this is — a recovery partition's own,
            // a boot partition's shared with the system, a temporary
            // start from memory, the legacy third-party base — is settled
            // before anything is changed, and a shape that cannot do what
            // it claims is refused rather than packed anyway.
            let mode = Mode { as_boot, as_recovery, shim: init_shim.is_some(), legacy_base: twrp_base.is_some(), embed: embed.is_some(), tight };
            mode.check(&partition, rd.find(paths::FIRST_STAGE).is_some() || rd.entries.iter().any(|e| e.name.starts_with("first_stage_ramdisk/")))?;
            let cmdline = effective_cmdline(cmdline.as_deref(), &mode)?;
            // A third-party base brings its own USB setup, whose rules bind
            // the port to the kernel's MTP function that no one here serves
            // and start a vibrator HAL whose haptics this recovery does not
            // ask for: with the base's rules out of the way the port follows
            // this recovery's own rules instead, and the motor answers only
            // the input events this recovery sends.
            if twrp_base.is_some() {
                strip_base_usb_and_haptics(&mut rd)?;
            }
            // A permanent install rebuilds the phone's boot ramdisk around
            // this recovery while keeping the stock first stage: the stock
            // recovery's own UI images (`res/images`, 8.4 MB) are never read
            // once `system/bin/recovery` is Skyward, and carrying them in a
            // 128 MiB boot partition beside the installers overflows it by
            // about 2 MiB. They are left out of the built image and of every
            // rebuild in `skyward_bootimg::merge`.
            if embed.is_some() && rd.find("res/images").is_some() {
                rd.remove_tree("res/images")?;
            }
            let read = |p: &PathBuf| std::fs::read(p).with_context(|| format!("read {}", p.display()));
            skyward_config::DeviceConfig::load(&config)?;
            rd.replace(paths::RECOVERY, read(&binary)?)?;
            // Install scripts look for the commands a stock recovery lacks
            // among its programs, and its unzip there too, a link to ziptool
            // until it points here; the recovery binary is each of them.
            let (_, recovery) = paths::RECOVERY.rsplit_once('/').expect("the recovery binary is in a folder");
            for command in paths::COMMANDS {
                // A third-party base may carry its own program of the same
                // name, as TWRP's does for avbctl: the recovery binary is
                // what these commands are, so a plain file there gives way
                // to the link.
                if rd.link(command, recovery).is_err() {
                    rd.remove_tree(command)?;
                    rd.link(command, recovery)?;
                }
            }
            rd.add(paths::CONFIG, 0o644, read(&config)?)?;
            rd.add(paths::FONT, 0o644, read(&font)?)?;
            rd.add(paths::MONO, 0o644, read(&mono)?)?;
            rd.add(paths::MONO_LICENSE, 0o644, read(&mono_license)?)?;
            // The installers the running ramdisk carries, one for each
            // branch the install page offers: the engine runs the script
            // inside the one chosen, as it runs any zip's. A build with
            // `--tight` leaves them out — its ramdisk is what a permanent
            // install rebuilds the boot image around, and the recovery
            // doing the rebuilding carries the files in its own ramdisk,
            // putting them in from there as it rebuilds — so each file is
            // in the images the recovery runs from once, shared between
            // the running recovery and the one a permanent install leaves.
            if !tight {
                for (path, apk) in paths::MAGISK.iter().zip(&magisk) {
                    rd.add(path, 0o644, read(apk)?)?;
                }
                // The KernelPatch tools, which the branch packages' scripts
                // run: the patcher embeds a kernel patch image into the
                // boot partition's kernel.
                for (path, tool) in paths::KPATCH_TOOLS.iter().zip(&kpatch_tools) {
                    rd.add(path, 0o755, read(tool)?)?;
                }
                // The KernelPatch branch packages, one for each
                // KernelPatch-family branch the install page offers: the
                // engine runs the script inside the one chosen, as it runs
                // a Magisk apk's.
                for (path, package) in paths::KPATCH.iter().zip(&kpatch) {
                    rd.add(path, 0o644, read(package)?)?;
                }
            }
            // A stock ramdisk may run logd without any scheduling profiles,
            // and logd stops as soon as it cannot find the one it asks for.
            if rd.find(paths::TASK_PROFILES).is_none() {
                rd.add(paths::TASK_PROFILES, 0o644, TASK_PROFILES.to_vec())?;
            }
            rd.add(paths::MTP_RC, 0o644, MTP_RC.to_vec())?;
            // A boot partition's ramdisk holds the first stage of the
            // installed system, which is what init looks for to tell a
            // start of the system from a start of the recovery: with the
            // folder there it lays out the system and hands over, and
            // without it the kernel's ramdisk is the whole of the root and
            // init runs the recovery's own script. Dropping the folder is
            // what makes this image come up in the recovery by itself,
            // with no request in misc for the bootloader to read, as a
            // recovery image built for a partition of its own does.
            if let Some(shim) = &init_shim {
                // The stock init stays at system/bin/init for the shim to
                // hand over to; the link that named it gives way to the
                // shim itself, a plain file a permanent install's
                // difference can carry.
                ensure!(rd.find(paths::STOCK_INIT).is_some(), "the ramdisk holds no {}, for a shim to hand over to", paths::STOCK_INIT);
                let program = read(shim)?;
                check_shim(&program).with_context(|| format!("{} is not a shim this ramdisk can start", shim.display()))?;
                if rd.find(paths::INIT).is_some() {
                    rd.remove_tree(paths::INIT)?;
                }
                rd.add(paths::INIT, 0o755, program)?;
            }
            if as_recovery && init_shim.is_none() {
                rd.remove_tree(paths::FIRST_STAGE)?;
            }
            // The property file, and only it: see `prop_default` for the
            // policy. On a stock base it is written whole — build
            // version out, the recovery's own properties in, each once.
            // The legacy base's file is its own build's, written for a
            // recovery that keeps this root, so only the lines that name
            // this recovery are made this recovery's there.
            //
            // A boot partition's ramdisk starts the installed system
            // too, but the system never reads this file: first-stage
            // init switches root to first_stage_ramdisk before any
            // property is loaded, and the properties the system runs
            // with come from the system's own partitions. Only the
            // recovery, which keeps this root, reads what is written
            // here. That is the whole of why a permanent image may carry
            // ro.secure=0 without the system coming up debuggable, and
            // `--as-boot` is what holds the packer to the conditions it
            // rests on: a first stage still there to switch to, and
            // nothing under it touched. A shim, when one is packed,
            // keeps the same bargain from the other side: a system
            // start is handed to the stock init with the first stage
            // exactly as the stock image holds it.
            let codename = skyward_config::DeviceConfig::load(&config)?.device.codename.clone();
            let held = rd
                .find(paths::PROP_DEFAULT)
                .with_context(|| format!("{} is not in the ramdisk", paths::PROP_DEFAULT))?
                .data
                .clone();
            let props = prop_default(&held, &codename, env!("CARGO_PKG_VERSION"), twrp_base.is_some());
            rd.replace(paths::PROP_DEFAULT, props)?;
            // The MTP rules go where init reads a rule file without being
            // told: `/system/etc/init/` is the folder init scans itself,
            // beside the base's own `vold.rc` and `logd.rc` there, so the
            // file needs no `import` line and gets none. An `import` of a
            // file init has already read on its own reads it a second time,
            // and the second read is what the stock init dies on: the
            // recovery never comes up and the phone restarts before the
            // screen ever lights.
            img.ramdisk = rd.encode_with(compression)?;
            // A command line written here is the bootloader's to add to its
            // own, and none of the stock one's is dropped: the phone's
            // kernel needs what Xiaomi put there to find its partitions.
            if let Some(line) = &cmdline {
                let mut base = img.header.cmdline.to_vec();
                let used = base.iter().position(|&b| b == 0).unwrap_or(base.len());
                let mut text = String::from_utf8_lossy(&base[..used]).into_owned();
                if !text.is_empty() && !text.ends_with(' ') {
                    text.push(' ');
                }
                text.push_str(line);
                let bytes = text.as_bytes();
                anyhow::ensure!(bytes.len() < base.len(), "the command line runs past the {} bytes the header holds", base.len());
                base[..bytes.len()].copy_from_slice(bytes);
                base[bytes.len()..].fill(0);
                img.header.cmdline = base.into_boxed_slice().try_into().expect("the command line is the header's own length");
            }
            let bytes = img.to_bytes()?;
            // With the image asked to carry the ramdisk a flash of the boot
            // partition leaves, that ramdisk — already gzipped as the
            // kernel reads it — is taken from the boot image named and put
            // into this one: a start from memory reads it, puts it in place
            // of the phone's own boot image's ramdisk, feet the result and
            // writes it back, so the phone is left as a flash from a
            // computer would leave it, without a second kernel carried
            // inside.
            // The bootloader holds the rollback index of each partition
            // against the one stored on the phone: the stock image set the
            // bar the built image has to keep up with, as an index below it
            // is refused as a rollback even unlocked. It is read of the
            // stock image, which is what the partition holds before this one
            // is written there, and not of a third-party base. An image
            // that carries no footer to read it of has none to keep up with:
            // zero says the least there is to say.
            let rollback_index = if no_vbmeta {
                0
            } else {
                avb::stock_rollback_index(&read(&stock)?)
                    .with_context(|| format!("{} has no vbmeta image the rollback index is read of", stock.display()))?
            };
            let footed_tight = |bytes: &[u8]| avb::footed_tight(bytes, &partition, size, &Sha256::digest(bytes), rollback_index);
            let footed = |bytes: &[u8]| avb::footed(bytes, &partition, size, &Sha256::digest(bytes), rollback_index);
            if embed.is_some() {
                // What the running recovery has that the phone's own ramdisk
                // does not is carried, gzipped as the kernel reads it, so a
                // permanent install can put it into the ramdisk the phone's
                // boot partition holds. The stock ramdisk carries the stock
                // init, which reads the flag a bootloader like Xiaomi's adds
                // to every start and goes on into the system whatever was
                // asked for; the init and the environment the recovery boots
                // under are only in the ramdisk built here, and a rebuild
                // that read them from the running root would take in the
                // whole of the installed system's `/system` and `/vendor`,
                // which are mounted over the ramdisk's own by the time an
                // install runs — the image would no longer fit the
                // partition. What is carried is therefore only the
                // difference: the files of this ramdisk that the stock one
                // does not hold, or holds with other contents, the
                // installers and this recovery's own tree left out — they
                // are already in the running recovery, and the recovery
                // doing the rebuilding puts them in from its files.
                let stock_ramdisk = BootImage::read(&stock)?.ramdisk;
                anyhow::ensure!(stock_ramdisk.starts_with(&[0x1f, 0x8b]), "the stock boot image's ramdisk is not gzipped, so its entries cannot be told apart");
                let stock_entries = Ramdisk::decode(&stock_ramdisk)?;
                let mut difference = Ramdisk { entries: Vec::new() };
                for entry in rd.entries.iter() {
                    if entry.name.starts_with("skyward/") || entry.name.starts_with("magiskpatch/") {
                        continue;
                    }
                    match stock_entries.entries.iter().find(|e| e.name == entry.name) {
                        Some(stock) if stock.mode == entry.mode && stock.data == entry.data => {}
                        _ => difference.entries.push(entry.clone()),
                    }
                }
                let packed = difference.encode_with(compression)?;
                println!("carry {} entries that differ from the stock ramdisk", difference.entries.len());
                rd.add(paths::ENV_RAMDISK, 0o644, packed)?;
                img.ramdisk = rd.encode_with(compression)?;
                let bytes = img.to_bytes()?;
                write(&out, &img, &footed_tight(&bytes)?)
            } else if tight {
                write(&out, &img, &footed_tight(&bytes)?)
            } else {
                write(&out, &img, &footed(&bytes)?)
            }
        }
        Cmd::Stock { config, out } => {
            let stock = skyward_config::DeviceConfig::load(&config)?.stock.with_context(|| format!("{} names no stock build", config.display()))?;
            println!(
                "version={}\npackage={}\npartition={}\nsha256={}\ngroup={}",
                stock.version,
                stock.package,
                stock.partition,
                stock.sha256,
                stock.group.as_deref().unwrap_or_default()
            );
            match out {
                Some(out) => take_stock_partition(&stock, &out),
                None => Ok(()),
            }
        }
        Cmd::Described { config, partitions, out } => {
            let stock = skyward_config::DeviceConfig::load(&config)?.stock.with_context(|| format!("{} names no stock build", config.display()))?;
            let partitions = if partitions.is_empty() { skyward_programs::phone::PARTITIONS.map(str::to_string).to_vec() } else { partitions };
            described::take(&stock.package, &partitions, &out)
        }
    }
}

/// The slack appended to the stock ramdisk's SELinux policy.
///
/// A KernelPatch build predating its < 5.10 policydb overflow guard hooks
/// `security_load_policy()` and then calls `security_read_policy()` to keep a
/// clean copy. On legacy kernels that read allocates using `policydb.len`,
/// which is the policy input length, while `policydb_write()` adds missing
/// type self-bits and can write past that allocation. `policydb_read()` stops
/// after the structures and ignores trailing bytes, and
/// `security_load_policy()` records the whole input length, so trailing
/// zeros give that readback enough room without changing the policy. The
/// slack compresses away in the gzipped ramdisk.
const SEPOLICY_SLACK: usize = 1 << 20;

/// Give a stock boot ramdisk's monolithic SELinux policy room for an old
/// KernelPatch's `security_read_policy()` readback. The legacy third-party
/// base is left alone, as its recovery init may load its own policy.
fn pad_stock_sepolicy(rd: &mut Ramdisk) -> Result<()> {
    let Some(e) = rd.entries.iter_mut().find(|e| e.name == paths::SEPOLICY) else {
        return Ok(());
    };
    ensure!(e.is_file(), "{} is not a regular file in the stock ramdisk", paths::SEPOLICY);
    e.data.resize(e.data.len() + SEPOLICY_SLACK, 0);
    Ok(())
}

/// Take the partition the configuration names out of the stock build's
/// full update package on its server, reading only what that partition
/// takes of it, and write it to `out` once its SHA-256 is the one the
/// configuration names.
fn take_stock_partition(stock: &skyward_config::Stock, out: &Path) -> Result<()> {
    let partition = stock.partition.as_str();
    let parent = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).with_context(|| format!("make {}", parent.display()))?;
    // Taken out beside where it goes, so it is moved there whole.
    let work = tempfile::Builder::new().prefix(".stock").tempdir_in(parent).with_context(|| format!("make a folder in {}", parent.display()))?;
    let payload = unpayload::Payload::open_url(&stock.package).with_context(|| format!("open {}", stock.package))?;
    let options = unpayload::ExtractOptions { output_dir: work.path().to_path_buf(), partitions: vec![partition.into()], ..Default::default() };
    let report = |event: unpayload::Event<'_>| match event {
        unpayload::Event::Started { partitions } => {
            for (name, bytes) in partitions {
                println!("taking {name} out of the package: {bytes} bytes");
            }
        }
        unpayload::Event::Extracted(image) => println!("took {} out: {} bytes", image.partition, image.size),
        unpayload::Event::Progress { .. } => {}
    };
    let taken = payload.extract(&options, &report).with_context(|| format!("take {partition} out of {}", stock.package))?;
    let image = taken.iter().find(|i| i.partition == partition).with_context(|| format!("{} holds no {partition} partition", stock.package))?;
    let sum = hex::encode(image.sha256.as_deref().context("the package's own sum of the image was not checked")?);
    ensure!(sum == stock.sha256, "the {partition} partition in {} has the SHA-256 {sum}, where the configuration names {}", stock.package, stock.sha256);
    std::fs::rename(&image.path, out).with_context(|| format!("move {} to {}", image.path.display(), out.display()))?;
    println!("wrote {} ({} bytes), its SHA-256 the one the configuration names", out.display(), image.size);
    Ok(())
}

/// The size of the partition `stock` fills: all of it, as the phone and a
/// full update package hold it, which its AVB footer ends. An image that
/// carries no footer, as `no_vbmeta` names it, is its whole file.
fn partition_size(stock: &Path, no_vbmeta: bool) -> Result<usize> {
    let mut file = File::open(stock).with_context(|| format!("open {}", stock.display()))?;
    let size = file.metadata().with_context(|| format!("stat {}", stock.display()))?.len();
    let mut magic = [0u8; 4];
    if size >= 64 {
        file.seek(SeekFrom::Start(size - 64)).with_context(|| format!("seek in {}", stock.display()))?;
        file.read_exact(&mut magic).with_context(|| format!("read {}", stock.display()))?;
    }
    if no_vbmeta {
        ensure!(
            &magic != b"AVBf",
            "{} ends in an AVB footer, which --no-vbmeta is not for: its size and rollback index are read of that footer",
            stock.display()
        );
        return Ok(usize::try_from(size)?);
    }
    ensure!(
        &magic == b"AVBf",
        "{} does not end in an AVB footer; give the whole recovery partition, as the phone or a full update package holds it",
        stock.display()
    );
    Ok(usize::try_from(size)?)
}

/// Take the third-party base's own USB and haptic setup out of its init
/// rules, keeping everything else as the base wrote it.
///
/// The base's USB rules answer `sys.usb.config=mtp,adb` by binding the port
/// to the kernel's own MTP function, which nothing here serves, over this
/// recovery's rules that bind its own served function; its haptic rules
/// start a vendor vibrator HAL whose motor plays on its own, where this
/// recovery plays the motor through the kernel's input events alone. Both
/// of the base's go: the port follows this recovery's own `skyward-mtp.rc`
/// alone, and the motor answers this recovery alone.
fn strip_base_usb_and_haptics(rd: &mut Ramdisk) -> Result<()> {
    for rc in ["init.recovery.usb.rc", "init.recovery.qcom.rc"] {
        let Some(e) = rd.entries.iter_mut().find(|e| e.name == rc) else { continue };
        let text = String::from_utf8_lossy(&e.data).into_owned();
        e.data = strip_sections(&text, "mtp", &["vendor.qti.vibrator"], &["start vendor.qti.vibrator", "setprop sys.usb.ffs.mtp.ready 0"]).into_bytes();
    }
    // The base's init does load `skyward-mtp.rc` (its property actions
    // run), but its `on fs && sys.usb.configfs=1` set-up is evaluated
    // while the base's own script is still handling `fs`, before it sets
    // `sys.usb.configfs` to 1: the function the mount names is never
    // made and the mount answers ENOENT, leaving no MTP endpoints. Only
    // that set-up is appended to `init.recovery.usb.rc`, which the base's
    // init reads, on `fs` alone so it runs after the base's own: the
    // property actions in `skyward-mtp.rc` already run, and adding them a
    // second time made the two copies bind the port over each other
    // (thyme's A17 TWRP base, 2026-12-22).
    let mtp = String::from_utf8_lossy(MTP_RC);
    let fs_only = mtp.split("\n\n").next().unwrap_or_default().replace("on fs && property:sys.usb.configfs=1", "on fs");
    if let Some(e) = rd.entries.iter_mut().find(|e| e.name == "init.recovery.usb.rc") {
        let mut text = String::from_utf8_lossy(&e.data).into_owned();
        text.push('\n');
        text.push_str(&fs_only);
        text.push('\n');
        e.data = text.into_bytes();
    }
    // The base's own interface and installer payloads are of no use to this
    // recovery, which draws its own pages from its own tree and installs
    // what it is given: the base's theme, its images, its licences and its
    // build's file lists together are 23 MB of dead weight in a ramdisk
    // that is read whole at every start. The base's Magisk patcher stays —
    // it is what patches a boot image for root — as do the shell links its
    // install scripts start with.
    for tree in [
        "twres",
        "res",
        "customzip",
        "license",
        "ramdisk-files.sha256sum",
        "ramdisk-files.txt",
        "twrp_ramdisk-timestamp",
        "relink_binaries-timestamp",
        "relink_libraries-timestamp",
        "FFiles",
    ] {
        let _ = rd.remove_tree(tree);
    }
    Ok(())
}

/// `rules` without the `on` sections that ask for `theme` as any of the
/// `sys.usb.config` they wait on, without the `service` sections named in
/// `services`, and without the single action `lines`. A USB section about
/// MTP goes whole, for this recovery's own rules bind a function of their
/// own there, while a HAL's start goes alone, keeping the actions around
/// it in the section it sits in.
fn strip_sections(rules: &str, theme: &str, services: &[&str], lines: &[&str]) -> String {
    let mut out = String::with_capacity(rules.len());
    let mut in_section = false;
    for line in rules.lines() {
        let t = line.trim();
        if t.starts_with("on ") {
            in_section = t.split_whitespace().skip(1).any(|w| {
                w.strip_prefix("property:sys.usb.config=")
                    .is_some_and(|v| v.split(',').any(|m| m == theme))
            });
        } else if t.starts_with("service ") {
            let name = t.split_whitespace().nth(1).unwrap_or_default();
            in_section = services.contains(&name);
        }
        if in_section || lines.contains(&t) {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// The shape of image being packed, as its switches say it. The shapes
/// are few and their conditions are the difference between an image
/// that starts the system and one that never can, so they are checked
/// in one place, before the ramdisk is changed at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mode {
    /// The ramdisk is a boot partition's, shared with the system start.
    as_boot: bool,
    /// The first stage is dropped: a temporary start from memory only.
    as_recovery: bool,
    /// A first-stage shim stands where `init` stands.
    shim: bool,
    /// The ramdisk is the legacy third-party base's, not the stock one.
    legacy_base: bool,
    /// The image carries the environment a permanent install is made from.
    embed: bool,
    /// The footer sits right behind the image, for `fastboot boot`.
    tight: bool,
}

impl Mode {
    fn check(&self, partition: &str, first_stage: bool) -> Result<()> {
        if self.as_recovery {
            ensure!(!self.embed, "--as-recovery is a temporary image only and may not --embed the environment a permanent install is made from: the difference cannot carry the first stage's removal, and an install from it would leave a phone that starts only into the recovery");
            ensure!(self.tight, "--as-recovery is a temporary image only and must be --tight: an image laid out over the whole partition invites the flash that would leave a phone that starts only into the recovery");
            // With a shim the temporary image is the permanent form
            // plus the tempboot mark: the shim reads the mark and
            // hands the start past the first stage. Without one,
            // dropping the first stage is all this switch does — and
            // on thyme that alone still boots the system, because
            // `force_normal_boot=1` makes the stock first stage
            // recreate the folder and switch root to it (proven
            // 2026-12-12); the shim is the way that works there.
        }
        if self.shim {
            ensure!(self.as_boot, "--init-shim stands in a boot partition's ramdisk and asks for --as-boot, whose property policy it keeps");
            ensure!(!self.legacy_base, "--init-shim is for a stock base: the legacy third-party base's init already reads the start for itself");
        }
        if self.as_boot {
            ensure!(!self.legacy_base, "--as-boot is a stock boot image's property policy: the legacy third-party base's ramdisk has no first stage for a system start to switch to, so the recovery's properties are not kept out of it that way. Pack the stock base with --as-boot, or the legacy base without it");
            ensure!(partition == "boot", "--as-boot builds for the boot partition, not {partition}: a recovery partition's ramdisk starts no system and needs no such policy");
            ensure!(
                first_stage || self.as_recovery,
                "the ramdisk holds no {}, so a system start has no first stage to switch to and the recovery's properties would be the system's: this is not a stock boot image, or the first stage was dropped without --as-recovery saying the image is temporary",
                paths::FIRST_STAGE
            );
        } else if partition == "boot" && !self.legacy_base {
            anyhow::bail!("a stock image packed for the boot partition says --as-boot, so the property policy that keeps the recovery's properties out of a system start is the one checked, not one assumed");
        }
        Ok(())
    }
}

/// The command line the header carries: the one given, with the
/// start-from-memory word settled. A temporary image carries
/// `skyward.tempboot=1`, added here when it was not given, so the
/// recovery tells that start from one off the partition by Skyward's
/// own word. The word is refused where the start is not from memory —
/// a permanent image carrying it would hide its own permanent install
/// — and the legacy base's word is refused on a stock base, where
/// forging it would keep the recovery reading a third party's mark
/// instead of its own. An image carrying the permanent environment is
/// itself started from memory, so it may carry the word too.
fn effective_cmdline(given: Option<&str>, mode: &Mode) -> Result<Option<String>> {
    let words: Vec<&str> = given.unwrap_or_default().split_whitespace().collect();
    let value = |name: &str| words.iter().find_map(|w| w.strip_prefix(name)?.strip_prefix('='));
    // A mark written twice with two values is not a mark the recovery
    // can read one way: which one it takes is the reader's order, not
    // the packer's to leave open.
    for name in [paths::TEMPBOOT_PARAM, paths::LEGACY_TEMPBOOT_PARAM] {
        let mut values = words.iter().filter_map(|w| w.strip_prefix(name)?.strip_prefix('='));
        if let Some(first) = values.next() {
            ensure!(values.all(|v| v == first), "{name} is written with more than one value");
        }
    }
    if !mode.legacy_base && value(paths::LEGACY_TEMPBOOT_PARAM).is_some() {
        anyhow::bail!("{} is the legacy third-party base's word: a stock base marks a start from memory {} instead", paths::LEGACY_TEMPBOOT_PARAM, paths::TEMPBOOT_CMDLINE);
    }
    match value(paths::TEMPBOOT_PARAM) {
        Some("1") => {
            ensure!(
                mode.as_recovery || mode.embed,
                "{} marks a start from memory, and this image is neither temporary (--as-recovery) nor carrying a permanent install (--embed): a permanent image carrying it would take itself for a temporary one",
                paths::TEMPBOOT_CMDLINE
            );
            Ok(given.map(str::to_string))
        }
        Some(other) => anyhow::bail!("{}={other} is not a word the recovery reads: a start from memory is {}", paths::TEMPBOOT_PARAM, paths::TEMPBOOT_CMDLINE),
        None if mode.as_recovery => Ok(Some(match given {
            Some(line) if !line.trim().is_empty() => format!("{line} {}", paths::TEMPBOOT_CMDLINE),
            _ => paths::TEMPBOOT_CMDLINE.to_string(),
        })),
        None => Ok(given.map(str::to_string)),
    }
}

/// The recovery's own properties: on an unlocked device adbd keeps root
/// when `ro.secure` is 0 and lets any computer in without authorization
/// when `ro.adb.secure` is 0. `update_engine` refuses a package built
/// before the recovery itself unless both of the last two are set; the
/// recovery checks packages against the installed system instead.
const RECOVERY_PROPS: [&str; 4] = ["ro.secure", "ro.adb.secure", "ro.debuggable", "ro.ota.allow_downgrade"];

/// What a recovery says of itself to the flashing toolboxes people use,
/// which ask the phone what it is before they offer to flash it: they
/// read the properties a third-party recovery has always written for
/// itself, and a phone that answers none of them is shown as one the
/// toolbox cannot place. The names are that recovery's own, so a
/// toolbox that knows it reads this recovery as a recovery too; the
/// version is this recovery's own, so nothing claims to be a build it
/// is not. This is a compatibility line in the recovery's own property
/// file, not a base: it stays on the stock base and goes when the
/// toolboxes learn Skyward's own name.
const TOLD_PROPS: [&str; 3] = ["ro.twrp.version", "ro.twrp.device.name", "ro.twrp.boot"];

/// The ramdisk's `prop.default` as this recovery leaves it.
///
/// On a stock base the file is written whole: the build-version lines
/// come out, for the recovery to fill in from the installed system,
/// and the recovery's own properties go in, each exactly once — a
/// stock file that already sets one, to either value, does not leave a
/// second line for init's later-line-wins reading to settle. On the
/// legacy third-party base the file is that build's own, already
/// written for a recovery that keeps this root, so only the lines
/// naming the recovery are made this one's, again exactly once.
///
/// Either way this file is the only place these properties are
/// written. Nothing under `first_stage_ramdisk` is touched, and no
/// property file of the installed system's is: a system start switches
/// root to the first stage before loading properties and reads its own
/// partitions', so the recovery's properties cannot reach it. The
/// conditions that rests on are [`Mode::check`]'s.
fn prop_default(held: &[u8], codename: &str, version: &str, legacy_base: bool) -> Vec<u8> {
    let mut out = if legacy_base {
        // The base's build props name its own recovery build, not the
        // installed system: the patch levels are put far in the future
        // (2099-12-31, TWRP's), and the key service reads them to tell
        // which build a key was made under — a metadata key the installed
        // system made is refused as INVALID_KEY_BLOB (-33) against them
        // (thyme's A17 port, 2026-12-22). Left out, Skyward fills them
        // from the installed system once its partitions are mounted, as
        // the stock base already does.
        let mut names: Vec<&str> = BUILD_VERSION.to_vec();
        names.extend(TOLD_PROPS);
        without(held, &names)
    } else {
        let mut names: Vec<&str> = BUILD_VERSION.to_vec();
        names.extend(RECOVERY_PROPS);
        names.extend(TOLD_PROPS);
        let mut props = without(held, &names);
        props.extend_from_slice(b"\nro.secure=0\nro.adb.secure=0\nro.debuggable=1\nro.ota.allow_downgrade=true\n");
        props
    };
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend_from_slice(format!("ro.twrp.version={version}\nro.twrp.device.name={codename}\nro.twrp.boot=1\n").as_bytes());
    out
}

/// Whether `program` can stand where `init` stands: a 64-bit aarch64
/// ELF with no interpreter, since it runs before any library is there
/// to load and the kernel will not start it otherwise. What it decides
/// once running is not checked here and cannot be.
fn check_shim(program: &[u8]) -> Result<()> {
    ensure!(program.len() >= 64 && &program[..4] == b"\x7fELF", "not an ELF program");
    ensure!(program[4] == 2, "not a 64-bit ELF program");
    ensure!(u16::from_le_bytes([program[18], program[19]]) == 183, "not an aarch64 program");
    let table = u64::from_le_bytes(program[32..40].try_into().expect("eight bytes")) as usize;
    let entry = u16::from_le_bytes([program[54], program[55]]) as usize;
    let count = u16::from_le_bytes([program[56], program[57]]) as usize;
    ensure!(count > 0 && entry >= 4 && table.checked_add(entry.saturating_mul(count)).is_some_and(|end| end <= program.len()), "its program headers run past the file");
    for i in 0..count {
        let kind = u32::from_le_bytes(program[table + i * entry..table + i * entry + 4].try_into().expect("four bytes"));
        ensure!(kind != 3, "it names an interpreter (PT_INTERP): a shim runs before any library is there, so it is linked statically or not at all");
    }
    Ok(())
}

/// What a recovery image says about the build it is: the version and patch
/// levels of its own ramdisk's system and vendor partition, which are older
/// than those installed beside it whenever the phone has taken an update.
/// The phone's secure services read these to tell the secure world which
/// build is running, and keys the installed system made are refused when
/// they say the wrong one, so they are left out here for the recovery to
/// fill in from the installed system once it has that mounted.
const BUILD_VERSION: [&str; 3] = ["ro.build.version.release", "ro.build.version.security_patch", "ro.vendor.build.security_patch"];

/// The scheduling profiles a recovery's programs look up by name. A
/// recovery's cgroup setup mounts no controllers, so of all a system's
/// profiles do, only the timer slack applies here.
const TASK_PROFILES: &[u8] = include_bytes!("task_profiles.json");

/// The init rules that give the USB port file transfer beside adb, which a
/// stock recovery does not offer.
const MTP_RC: &[u8] = include_bytes!("mtp.rc");

/// A property file without the lines that set any of `names`.
fn without(props: &[u8], names: &[&str]) -> Vec<u8> {
    let mut out = Vec::with_capacity(props.len());
    for line in props.split_inclusive(|b| *b == b'\n') {
        let key = line.split(|b| *b == b'=').next().unwrap_or_default();
        if !names.iter().any(|n| n.as_bytes() == key) {
            out.extend_from_slice(line);
        }
    }
    out
}

/// Write `bytes`, the image `img` makes, to `out`.
fn write(out: &Path, img: &BootImage, bytes: &[u8]) -> Result<()> {
    std::fs::write(out, bytes).with_context(|| format!("write {}", out.display()))?;
    println!(
        "wrote {} ({} bytes kernel, {} bytes ramdisk, {} bytes in all)",
        out.display(),
        img.kernel.len(),
        img.ramdisk.len(),
        bytes.len()
    );
    Ok(())
}

fn list(image: &Path) -> Result<()> {
    let img = BootImage::read(image)?;
    let h = &img.header;
    println!(
        "header v{}  kernel {} bytes  ramdisk {} bytes  {:?}",
        h.header_version(),
        img.kernel.len(),
        img.ramdisk.len(),
        h.osversionpatch
    );
    if img.ramdisk.is_empty() {
        return Ok(());
    }
    let rd = Ramdisk::decode(&img.ramdisk)?;
    for e in &rd.entries {
        println!("{:06o} {:>5}:{:<5} {:>10}  {}", e.mode, e.uid, e.gid, e.data.len(), e.name);
    }
    println!("{} entries", rd.entries.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lines_that_set_a_name_are_the_only_ones_left_out() {
        let props = b"ro.build.id=TQ\nro.build.version.release=13\nro.build.version.release_or_codename=13\nro.product.name=ishtar\n\
ro.vendor.build.security_patch=2026-10-01\nro.vendor.build.security_patch_level=1\n";
        let out = without(props, &BUILD_VERSION);
        let text = String::from_utf8(out).expect("property files are text");
        assert!(!text.contains("ro.build.version.release=13"));
        assert!(!text.contains("ro.vendor.build.security_patch=2026-10-01"), "the vendor partition's patch level is left out too");
        assert!(text.contains("ro.build.version.release_or_codename=13"), "a longer name is left alone");
        assert!(text.contains("ro.vendor.build.security_patch_level=1"), "a longer name is left alone");
        assert!(text.contains("ro.build.id=TQ") && text.contains("ro.product.name=ishtar"));
    }

    #[test]
    fn the_profiles_name_all_the_recovery_asks_for() {
        let profiles: serde_json::Value = serde_json::from_slice(TASK_PROFILES).expect("the profiles are JSON");
        let names = |key: &str| -> Vec<String> {
            profiles[key].as_array().expect("a list").iter().map(|p| p["Name"].as_str().expect("a name").to_string()).collect()
        };
        let (plain, aggregate) = (names("Profiles"), names("AggregateProfiles"));
        // What libprocessgroup asks for when a program sets its scheduling
        // policy, and what the recovery's own init scripts give logd.
        let asked = [
            "SCHED_SP_DEFAULT",
            "SCHED_SP_BACKGROUND",
            "SCHED_SP_FOREGROUND",
            "SCHED_SP_TOP_APP",
            "SCHED_SP_SYSTEM",
            "SCHED_SP_RT_APP",
            "CPUSET_SP_DEFAULT",
            "CPUSET_SP_BACKGROUND",
            "CPUSET_SP_FOREGROUND",
            "CPUSET_SP_TOP_APP",
            "CPUSET_SP_SYSTEM",
            "CPUSET_SP_RESTRICTED",
            "BlkIOBackground",
            "BlkIOForeground",
            "ServiceCapacityLow",
        ];
        for name in asked {
            assert!(plain.iter().chain(&aggregate).any(|n| n == name), "{name} is missing");
        }
        for a in profiles["AggregateProfiles"].as_array().expect("a list") {
            for part in a["Profiles"].as_array().expect("a list") {
                let part = part.as_str().expect("a name");
                assert!(plain.iter().any(|n| n == part), "{} is made of {part}, which is not a profile", a["Name"]);
            }
        }
    }

    #[test]
    fn the_partition_is_as_large_as_a_stock_image_ending_in_its_footer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recovery.img");
        let mut whole = vec![0u8; 8192];
        whole[8192 - 64..8192 - 60].copy_from_slice(b"AVBf");
        std::fs::write(&path, &whole).unwrap();
        assert_eq!(partition_size(&path).unwrap(), 8192);
        std::fs::write(&path, &whole[..8000]).unwrap();
        assert!(partition_size(&path).is_err(), "an image cut short of its partition's end");
        std::fs::write(&path, b"AVBf").unwrap();
        assert!(partition_size(&path).is_err(), "too short to end in a footer");
    }

    fn mode() -> Mode {
        Mode { as_boot: false, as_recovery: false, shim: false, legacy_base: false, embed: false, tight: false }
    }

    #[test]
    fn a_boot_ramdisk_says_its_property_policy_or_is_refused() {
        // The stock leg: a boot partition's ramdisk, first stage kept
        // for the permanent form, dropped only for the temporary one.
        let permanent = Mode { as_boot: true, shim: true, embed: true, ..mode() };
        assert!(permanent.check("boot", true).is_ok());
        assert!(permanent.check("boot", false).is_err(), "no first stage, no system start to keep the properties out of");
        assert!(permanent.check("recovery", true).is_err(), "a recovery partition needs no such policy");
        let temporary = Mode { as_boot: true, as_recovery: true, tight: true, ..mode() };
        assert!(temporary.check("boot", true).is_ok(), "the first stage is there to drop");
        assert!(Mode { embed: true, ..temporary }.check("boot", true).is_err(), "a temporary image carries no permanent install");
        assert!(Mode { tight: false, ..temporary }.check("boot", true).is_err(), "a temporary image is not laid out over the partition");
        assert!(Mode { shim: true, ..temporary }.check("boot", true).is_ok(), "the shim reads the tempboot mark and hands the start past the first stage");
        // Unsaid is refused, on either base that could mean it.
        assert!(mode().check("boot", true).is_err(), "a stock boot image without --as-boot");
        assert!(mode().check("recovery", false).is_ok(), "a recovery partition's own image, as upstream packs it");
        // The legacy leg is the one shape exempt, and it may not borrow
        // the stock policy it cannot keep.
        let legacy = Mode { legacy_base: true, embed: true, ..mode() };
        assert!(legacy.check("boot", false).is_ok());
        assert!(Mode { as_boot: true, ..legacy }.check("boot", false).is_err());
        assert!(Mode { shim: true, as_boot: true, ..legacy }.check("boot", false).is_err());
        assert!(Mode { shim: true, ..mode() }.check("boot", true).is_err(), "a shim asks for --as-boot");
    }

    #[test]
    fn a_start_from_memory_is_marked_in_skywards_own_word() {
        let temporary = Mode { as_boot: true, as_recovery: true, tight: true, ..mode() };
        assert_eq!(effective_cmdline(None, &temporary).unwrap().as_deref(), Some("skyward.tempboot=1"));
        // The temporary form that boots the recovery on thyme: the
        // shim stands at `init`, reads the mark, and hands the start
        // past the first stage `force_normal_boot=1` would divert.
        let shimmed = Mode { shim: true, ..temporary };
        assert!(shimmed.check("boot", true).is_ok());
        assert_eq!(effective_cmdline(None, &shimmed).unwrap().as_deref(), Some("skyward.tempboot=1"));
        assert_eq!(
            effective_cmdline(Some("console=tty0"), &temporary).unwrap().as_deref(),
            Some("console=tty0 skyward.tempboot=1"),
            "the word given is kept and the mark added"
        );
        assert_eq!(
            effective_cmdline(Some("skyward.tempboot=1"), &temporary).unwrap().as_deref(),
            Some("skyward.tempboot=1"),
            "marked once, not twice"
        );
        assert!(effective_cmdline(Some("skyward.tempboot=0"), &temporary).is_err());
        assert!(effective_cmdline(Some("skyward.tempboot=1 skyward.tempboot=0"), &temporary).is_err(), "one mark, one value");
        assert!(effective_cmdline(Some("twrpfastboot=1"), &temporary).is_err(), "the third party's word is not forged on a stock base");
        let permanent = Mode { as_boot: true, shim: true, ..mode() };
        assert!(effective_cmdline(Some("skyward.tempboot=1"), &permanent).is_err(), "a permanent image does not take itself for a temporary one");
        assert_eq!(effective_cmdline(None, &permanent).unwrap(), None);
        // The legacy leg is started from memory and carries the install,
        // so it may carry both words while the recovery learns its own.
        let legacy = Mode { legacy_base: true, embed: true, ..mode() };
        assert_eq!(
            effective_cmdline(Some("skyward.tempboot=1"), &legacy).unwrap().as_deref(),
            Some("skyward.tempboot=1")
        );
    }

    #[test]
    fn the_recoverys_properties_are_written_once_and_nowhere_else() {
        let stock = b"ro.build.version.release=13\nro.secure=1\nro.adb.secure=1\nro.debuggable=0\nro.twrp.version=3.7.0\nro.product.name=thyme\n";
        let out = String::from_utf8(prop_default(stock, "thyme", "0.6.0", false)).unwrap();
        for line in ["ro.secure=0", "ro.adb.secure=0", "ro.debuggable=1", "ro.ota.allow_downgrade=true", "ro.twrp.version=0.6.0", "ro.twrp.device.name=thyme", "ro.twrp.boot=1"] {
            assert_eq!(out.matches(line).count(), 1, "{line} once in:\n{out}");
        }
        assert!(!out.contains("ro.secure=1") && !out.contains("ro.twrp.version=3.7.0"), "the stock values do not linger:\n{out}");
        assert!(!out.contains("ro.build.version.release"), "the build version is the installed system's to say");
        assert!(out.contains("ro.product.name=thyme"), "what is not the recovery's to set stays");
        // The legacy base's file is its own build's: its properties stay,
        // only the naming lines become this recovery's, once.
        let base = b"ro.secure=0\nro.build.version.security_patch=2099-12-31\nro.twrp.version=3.7.0\nro.twrp.boot=1\n";
        let out = String::from_utf8(prop_default(base, "thyme", "0.6.0", true)).unwrap();
        assert!(out.contains("ro.build.version.security_patch=2099-12-31"), "the legacy file is left as its build wrote it");
        assert_eq!(out.matches("ro.twrp.boot=1").count(), 1);
        assert!(out.contains("ro.twrp.version=0.6.0") && !out.contains("3.7.0"));
        // A file whose last line has no newline keeps that line its own.
        let out = String::from_utf8(prop_default(b"ro.secure=0", "thyme", "0.6.0", true)).unwrap();
        assert!(out.starts_with("ro.secure=0\nro.twrp.version="), "{out}");
    }

    #[test]
    fn a_shim_is_a_static_aarch64_program_or_it_is_refused() {
        let elf = |machine: u16, interp: bool| {
            let mut program = vec![0u8; 64 + 56];
            program[..4].copy_from_slice(b"\x7fELF");
            program[4] = 2;
            program[18..20].copy_from_slice(&machine.to_le_bytes());
            program[32..40].copy_from_slice(&64u64.to_le_bytes());
            program[54..56].copy_from_slice(&56u16.to_le_bytes());
            program[56..58].copy_from_slice(&1u16.to_le_bytes());
            if interp {
                program[64..68].copy_from_slice(&3u32.to_le_bytes());
            }
            program
        };
        assert!(check_shim(&elf(183, false)).is_ok());
        assert!(check_shim(&elf(183, true)).is_err(), "an interpreter is a library that is not there yet");
        assert!(check_shim(&elf(62, false)).is_err(), "x86-64 does not run on the phone");
        assert!(check_shim(b"#!/bin/sh\n").is_err(), "a script has no interpreter either");
        let mut headless = elf(183, false);
        headless[56..58].copy_from_slice(&0u16.to_le_bytes());
        assert!(check_shim(&headless).is_err(), "no program headers, nothing for the kernel to load");
        assert!(check_shim(&elf(183, false)[..40]).is_err(), "cut short");
    }

    #[test]
    fn a_file_without_a_last_newline_keeps_its_last_line() {
        let out = without(b"a=1\nro.build.version.release=13", &BUILD_VERSION);
        assert_eq!(out, b"a=1\n");
        let kept = without(b"a=1\nb=2", &BUILD_VERSION);
        assert_eq!(kept, b"a=1\nb=2");
    }

    #[test]
    fn the_stock_policy_carries_slack_for_an_old_kernelpatch_readback() {
        let file = |name: &str, data: Vec<u8>| skyward_bootimg::Entry {
            name: name.into(),
            mode: 0o100644,
            uid: 0,
            gid: 0,
            mtime: 0,
            nlink: 1,
            dev: (0, 0),
            rdev: (0, 0),
            data,
        };
        let policy = vec![0x8c, 0xff, 0x7c, 0xf9, 1, 2, 3, 4];
        let mut rd = Ramdisk {
            entries: vec![file(paths::SEPOLICY, policy.clone()), file("prop.default", b"ro.secure=1".to_vec())],
        };
        pad_stock_sepolicy(&mut rd).unwrap();
        let padded = rd.find(paths::SEPOLICY).unwrap();
        assert_eq!(&padded.data[..policy.len()], policy.as_slice());
        assert_eq!(padded.data.len(), policy.len() + SEPOLICY_SLACK);
        assert!(padded.data[policy.len()..].iter().all(|&b| b == 0));
        assert_eq!(rd.find("prop.default").unwrap().data, b"ro.secure=1", "only the policy grows");
        // A base without a policy is left as it is.
        let mut base = Ramdisk { entries: vec![file("prop.default", b"ro.secure=0".to_vec())] };
        pad_stock_sepolicy(&mut base).unwrap();
        assert!(base.find(paths::SEPOLICY).is_none());
    }
}
