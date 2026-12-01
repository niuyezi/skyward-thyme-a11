![Skyward Recovery](assets/hero.jpg)

# Skyward Recovery — Xiaomi 10S (thyme)

English | [简体中文](README.md)

This fork ports [kirklin/skyward](https://github.com/kirklin/skyward) to the **Xiaomi 10S (thyme, M2102J2SC)**, targeting the **ANXIN ROM 12.5.3.0** (MIUI 12.5.3 / Android 11, SDK 30) fastboot package.

Upstream Skyward targets Android 13+ A/B devices with dynamic partitions: a dedicated recovery partition, AIDL KeyMint, GKI boot images. thyme is an Android 11 **recovery-in-boot** device. Each gap is closed below, and Skyward runs fully on this 4.19-kernel phone.

## Adaptation for ANXIN 12.5.3.0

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

The device differences live in [`devices/thyme.toml`](devices/thyme.toml).

## Status

| Feature | State |
| --- | --- |
| Temp boot (`fastboot boot`, no misc write, no partition written) | ✅ verified on device |
| Permanent install (one-tap write-back from the install page, dual-boot) | ✅ verified on device |
| Touch / display / 60 Hz | ✅ |
| Clock clear of the camera hole | ✅ |
| Slot reading | ✅ |
| Data decryption (primary user's lockscreen credential) | ✅ verified on device |
| USB: MTP file transfer + adb side by side | ✅ verified on device |
| exFAT USB drives | ✅ |
| Haptics (aw8697 waveform synthesis) | ✅ |
| Wi-Fi | ❌ not fixed (below) |
| Multi-user / second-space decryption | ❌ not fixed (below) |

## Known issues (not fixed)

- **Wi-Fi does not work**: the QCA6391 driver (`qca_cld3_qca6390`) loads and the chip powers up, but turning WLAN on inside the recovery ends by restarting the phone. The switch is **shown but disabled** (`disabled = true` in `devices/thyme.toml`); nothing of the driver is started until this is mended.
- **Multi-user decryption fails**: the primary user's (user 0) lockscreen credential decrypts data fine; credentials of a **second user / second space** fail with key service refused (error `-26`). On multi-user devices, decrypt with the primary user's credential first.

## Usage

### Temp boot (recommended, zero risk)

```sh
# with the phone in fastboot mode
fastboot boot skyward-<version>-thyme.img
```

- **No partition is written** (boot, misc untouched); a reboot puts everything back.
- Lands straight in Skyward Recovery, no key combination needed.

### Permanent install (dual-boot)

Pick the install option on Skyward's install page and the recovery is written into the current slot's boot partition:

- the temp-boot image carries a combined ramdisk of the stock first stage plus Skyward;
- on install, the current slot's boot partition is read, **the stock kernel and header are kept and only the ramdisk is replaced**, AVB digests recomputed, and the image written back;
- afterwards **a normal restart boots the system, Volume-Up + Power boots Skyward Recovery** — system and recovery share one boot partition;
- the rebuild runs on a background thread, so the page stays live.

### Back to stock

The install rewrites the current slot's boot and its vbmeta digests. To return to stock, flash the stock trio, or the phone loops on the logo:

```sh
fastboot flash boot boot.img
fastboot flash vbmeta vbmeta.img --disable-verity --disable-verification
fastboot flash misc misc.img
```

## Building

No local Rust toolchain needed; builds run on GitHub Actions (`.github/workflows/build-thyme.yml`). Build inputs (published as release assets, not committed):

- `boot.img` from the `stock-boot` release: the stock boot image, giving the partition size and the AVB footer baseline;
- `twrp-thyme.img` from the `twrp-base` release: the TWRP base, giving the init and userspace that boot straight into the recovery.

CI produces **a single image**, `skyward-<sha>-thyme.img` (SHA-256 in the build log). It is both the temp-boot image and the carrier of the ramdisk the permanent install writes back.

See the README of [kirklin/skyward](https://github.com/kirklin/skyward) for the full upstream build.

## Credits

- [kirklin/skyward](https://github.com/kirklin/skyward) — the upstream project
- TWRP for thyme — the temp-boot base and the Android 11 HIDL reference

## License

[GPL-3.0-or-later](LICENSE)
