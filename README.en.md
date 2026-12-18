![Skyward Recovery](assets/hero.jpg)

# Skyward Recovery — Xiaomi 10S (thyme)

English | [简体中文](README.md)

A fork of [kirklin/skyward](https://github.com/kirklin/skyward) for the **Xiaomi 10S (thyme, M2102J2SC)**.

> Ported and maintained by **niuyezi** ([@niuyezi](https://github.com/niuyezi)).

> **Current target: AnXin ROM 12.5.3.0 (MIUI 12.5.3 / Android 11, SDK 30).**
> (Only this one build is adapted so far; other builds are still waiting.)

Upstream Skyward targets Android 13+ A/B devices with dynamic partitions: a dedicated recovery partition, AIDL KeyMint, GKI boot images. thyme is an Android 11 **recovery-in-boot** device with a 4.19 kernel and HIDL-only HALs. Each gap is closed below, and only then does Skyward run fully on this phone.

## What this fork does that upstream does not

| Feature | What it does |
| --- | --- |
| **Permanent install with no computer (recovery beside the system)** | From a temp boot, one tap on the install page writes the recovery into the current slot's boot: the image is rebuilt in place from the running ramdisk, keeping the stock kernel and header and re-footing it with vbmeta and an AVB footer. Afterwards the phone boots the system normally and comes up in Skyward with volume-up + power, both in one boot partition |
| **Data decryption with no lockscreen credential** | MIUI still writes spblob and enrolls a Gatekeeper credential when no password is set; the HAT is supplied here (all three stretched forms of `default-password` are tried), and a CE key wrapped by KeyMint in hardware falls back to `Unwrap::Hardware` |
| **Safe write-back for patch managers** | Magisk / Magisk Alpha / Kitsune and APatch / FolkPatch / Aster are supported; the boot image is checked for an existing manager and two are never stacked; KernelPatch no longer overwrites the partition with `kptools repack` (which drops the AVB footer and makes the bootloader fall back to the other slot) — the recovery keeps the ramdisk and header, swaps only the kernel and re-foots it |
| **boot-as-recovery packing** | One command packs the recovery into the boot image's ramdisk, keeping the stock partition size and footer layout |
| **Temp boot on a TWRP base** | A TWRP ramdisk base sidesteps the stock init's version check, so `fastboot boot` lands straight in the recovery |
| **WLAN bring-up** | Firmware is taken from the modem partition as the phone's fstab mounts it (vfat + slotselect), modules load in `modules.dep` order, and a start from memory runs the phone's own kernel. Following a port that works on this phone, a QRTR nameserver and the CNSS daemon are started as well: on a 4.19 kernel the QCA6390's QMI WLFW service is found through them, and without them the firmware starts and never answers, so cnss2 restarts the phone at `restart_level=SYSTEM`. Awaiting a device test |
| **Built-in browser** | A WPE WebKit runs in a chroot sandbox under its own uid, apart from the recovery; its runtime is downloaded and checked on first use (about 40 MB), the page's frames reach the screen through shared memory, and it has an address bar, back and forward, reload and a download manager. It needs a network: a WLAN joined, or the data partition open |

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

[AGPL-3.0-or-later](LICENSE)
