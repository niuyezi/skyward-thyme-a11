![Skyward Recovery](assets/hero.jpg)

# Skyward Recovery — Xiaomi 10S (thyme)

English | [简体中文](README.md)

A fork of [kirklin/skyward](https://github.com/kirklin/skyward) for the **Xiaomi 10S (thyme, M2102J2SC)**.

> **Current target: ANXIN ROM 12.5.3.0 (MIUI 12.5.3 / Android 11, SDK 30).**
> (Only this one build is adapted so far; other builds are still waiting.)

Upstream Skyward targets Android 13+ A/B devices with dynamic partitions: a dedicated recovery partition, AIDL KeyMint, GKI boot images. thyme is an Android 11 **recovery-in-boot** device with a 4.19 kernel and HIDL-only HALs. Each gap is closed below, and only then does Skyward run fully on this phone.

## Adaptation for thyme / ANXIN 12.5.3.0

| Difference | How it is adapted |
| --- | --- |
| No dedicated recovery partition; the recovery is packed in the boot image's ramdisk | `skyward-pack recovery --as-boot --partition boot`, built on the stock boot.img, keeping the stock partition size and AVB footer layout |
| Xiaomi's stock init checks the system's version; `fastboot boot` of a stock-style image bounces into the system | The temp-boot image is built on a TWRP ramdisk base, whose AOSP init tells a recovery start from a system start by the bootloader's flags — `fastboot boot` lands straight in the recovery |
| HIDL-only HALs (keymaster@4.0, boot@1.0/1.1, gatekeeper@1.0) | A HIDL `keymaster@4.0` client (plain-union KeyParameter layout) is added, unified behind a `KeyMint` enum with the AIDL path; slot reading goes through HIDL boot@1.0/1.1 with a `ro.boot.slot_suffix` fallback; key service discovery tries AIDL first, then HIDL, starting hwservicemanager when needed |
| The demoted qseecomd cannot register its listener; every valid blob returns `-33 INVALID_KEY_BLOB` | Before starting qseecomd, `/dev/qseecom` is set to `system:drmrpc 0660` and `/dev/ion` to `system:system 0644` |
| Every binder call returned `BAD_TYPE (-2147483647)` on Android 11 | The AIDL header in `parcel.rs` changed from `RECO` to AOSP's `SYST` |
| A computer only knows the maker's USB IDs for a composite device | The MTP rules use the maker's `0x2717:0xff68` `mtp,adb` composite configuration, adb and MTP side by side; the dead trigger that never started adbd is fixed |
| Kernel 4.19, pre-GKI, all modules on the vendor partition | The vendor `exfat.ko` is loaded on demand (exFAT USB drives); panel and touch drivers are built in |
| The motor is an Awinic aw8697 | Its resonant frequency is read from the driver's `f0_value`; click and screen-off tick waveforms are synthesized at that frequency and played over the force-feedback interface |
| The panel shows snow-like bands at 90 Hz (this dtbo) | Locked to 60 Hz |
| The camera hole sits over the default clock position | `clock_x_dp = 65.7`, `clock_y_dp = -4.0` — the clock starts clear of the hole |
| Partition links carry the slot suffix (`boot_a`/`modem_a`; there is no `boot`/`modem`) | Every partition path is built from `Slot::suffix()`; bare names are never used |
| The modem partition is vfat, mounted at `/vendor/firmware_mnt` | WLAN firmware is read after mounting it as the phone's own `fstab.qcom` says, and the mount is retried without its SELinux labels when the kernel refuses them |

The device differences live in [`devices/thyme.toml`](devices/thyme.toml).

## What this fork does that upstream does not

| Feature | What it does |
| --- | --- |
| **Permanent install with no computer (dual-boot)** | From a temp boot, one tap on the install page writes the recovery into the current slot's boot: the image is rebuilt in place from the running ramdisk, keeping the stock kernel and header and re-footing it with vbmeta and an AVB footer. Afterwards the phone boots the system normally and comes up in Skyward with volume-up + power, both in one boot partition |
| **Data decryption with no lockscreen credential** | MIUI still writes spblob and enrolls a Gatekeeper credential when no password is set; the HAT is supplied here (all three stretched forms of `default-password` are tried), and a CE key wrapped by KeyMint in hardware falls back to `Unwrap::Hardware` |
| **Per-user decryption (multi-user / phone clone)** | After decrypting, each user is asked in turn rather than only the owner |
| **Safe write-back for patch managers** | Magisk / Magisk Alpha / Kitsune and APatch / FolkPatch / Aster are supported; the boot image is checked for an existing manager and two are never stacked; KernelPatch no longer overwrites the partition with `kptools repack` (which drops the AVB footer and makes the bootloader fall back to the other slot) — the recovery keeps the ramdisk and header, swaps only the kernel and re-foots it |
| **boot-as-recovery packing** | One command packs the recovery into the boot image's ramdisk, keeping the stock partition size and footer layout |
| **Temp boot on a TWRP base** | A TWRP ramdisk base sidesteps the stock init's version check, so `fastboot boot` lands straight in the recovery |
| **WLAN bring-up** | Firmware is taken from the modem partition as the phone's fstab mounts it (vfat + slotselect); modules load in `modules.dep` order, and nothing is loaded when the platform device is missing, which would otherwise take the kernel down |

## Status

| Feature | State |
| --- | --- |
| Temp boot (`fastboot boot`, no misc write, no partition written) | ✅ verified on device |
| Permanent install (one-tap write-back, dual-boot) | ✅ verified on device |
| Touch / display / 60 Hz | ✅ |
| Clock clear of the camera hole | ✅ |
| Slot reading | ✅ |
| Data decryption (owner's lockscreen credential) | ✅ verified on device |
| Data decryption (no lockscreen credential) | ✅ verified on device |
| USB: MTP file transfer + adb side by side | ✅ verified on device |
| exFAT USB drives | ✅ |
| Haptics (aw8697 waveform synthesis) | ✅ verified on device |
| Magisk family patching (Magisk / Alpha / Kitsune) | ✅ verified on device |
| KernelPatch patching (APatch / FolkPatch / Aster) | 🟡 implemented, awaiting device test |
| Multi-user / phone clone decryption | 🟡 implemented, awaiting device test |
| WLAN | 🟡 implemented, awaiting device test |

## Usage

### Temp boot (recommended, zero risk)

```sh
# with the phone in fastboot mode
fastboot boot skyward-<version>-thyme.img
```

- **No partition is written** (neither boot nor misc); a reboot restores everything.
- Lands directly in Skyward Recovery, no key combination needed.

### Permanent install (dual-boot)

Choosing the permanent install on Skyward's install page writes the recovery into the current slot's boot partition:

- the temp-boot image carries a combined ramdisk of the stock first stage and Skyward;
- the install reads the current slot's boot, **keeps the stock kernel and header, replaces only the ramdisk**, recomputes the AVB data and writes it back;
- afterwards the phone **boots the system normally and comes up in Skyward with volume-up + power**;
- the rebuild runs on a background thread, so the screen stays responsive.

### Going back to stock

A permanent install rewrites the current slot's boot and its vbmeta data. To go back, flash the stock trio, or the phone loops at the logo:

```sh
fastboot flash boot boot.img
fastboot flash vbmeta vbmeta.img --disable-verity --disable-verification
fastboot flash misc misc.img
```

## Building

No Rust toolchain is needed locally: the image is built by GitHub Actions (`.github/workflows/build-thyme.yml`). The inputs are published as releases, not committed:

- `boot.img` from the `stock-boot` release: the stock boot image, giving the partition size and AVB footer baseline;
- `twrp-thyme.img` from the `twrp-base` release: the TWRP base, giving an init and user space that boot straight into the recovery.

CI produces **one image**, `skyward-<sha>-thyme.img` (SHA-256 in the build log). It is both the temp-boot image and the carrier of the ramdisk a permanent install needs.

For upstream's own build instructions see [kirklin/skyward](https://github.com/kirklin/skyward).

## Credits

- [kirklin/skyward](https://github.com/kirklin/skyward) — upstream
- TWRP for thyme — temp-boot base and reference for the Android 11 HIDL work

## License

[GPL-3.0-or-later](LICENSE)
