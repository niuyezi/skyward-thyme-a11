![Skyward Recovery](assets/hero.jpg)

# Skyward Recovery — Xiaomi 10S (thyme)

English | [简体中文](README.md)

A fork of [kirklin/skyward](https://github.com/kirklin/skyward) for the **Xiaomi 10S (thyme, M2102J2SC)**.

> Ported and maintained by **niuyezi** ([@niuyezi](https://github.com/niuyezi)).

> **Three lines are adapted, one image each:** Android 11 (MIUI 12.5.3 / AnXin ROM 12.5.3.0, kernel `4.19.113`), Android 12 (MIUI 13 / `V13.0.10.0.SGACNXM`, kernel `4.19.157-perf-g61dd92dde17b`) and Android 13 (HyperOS 1.0.4 / `OS1.0.4.0.TGACNXM`, kernel `4.19.157-perf-g92c089fc2d37`).
> One image carries one kernel, and the vendor modules (WLAN among them) are checked against it by vermagic, so a cross-generation image has its modules refused (`Exec format error`): each line is packed on its own stock boot. Later builds are not adapted.

Upstream Skyward targets Android 13+ A/B devices with dynamic partitions: a dedicated recovery partition, AIDL KeyMint, GKI boot images. thyme is a **recovery-in-boot** device with no recovery partition, a 4.19 kernel and HIDL-only HALs, and its key stack had to be rebuilt for it. What follows is what was done for this phone.

## Device work in this fork

| Work | What it does |
| --- | --- |
| **Permanent install with no computer (recovery beside the system)** | From a temp boot, one tap on the install page writes the recovery into the current slot's boot: the image is rebuilt in place from the running ramdisk, keeping the stock kernel and header and re-footing it with vbmeta and an AVB footer. Afterwards the phone boots the system normally and comes up in Skyward with volume-up + power, both in one boot partition |
| **boot-as-recovery packing** | One command packs the recovery into the boot image's ramdisk, keeping the stock partition size and footer layout |
| **Patch managers coexist** | Magisk / Magisk Alpha / Kitsune and APatch / FolkPatch / Aster all work; before writing back, the boot image is checked for a manager already in it and two are never stacked; the KernelPatch family does not go through `kptools repack` (which drops the AVB footer and makes the bootloader fall back to the other slot) — the recovery keeps the ramdisk and header, swaps only the kernel and re-foots it; a permanent image keeps Magisk's first-stage chain intact, so root survives it |
| **WLAN bring-up** | Firmware is taken from the modem partition as the phone's fstab mounts it (vfat + slotselect), modules load in `modules.dep` order, and a start from memory runs the phone's own kernel. A QRTR nameserver and the CNSS daemon are started as well: on a 4.19 kernel the QCA6390's QMI WLFW service is found through them, and without them the firmware starts and never answers, so cnss2 restarts the phone at `restart_level=SYSTEM` |

## Usage

### Temp boot (recommended, zero risk)

```sh
# with the phone in fastboot mode, the image of its generation
fastboot boot skyward-<sha>-thyme-stock-a11.img   # Android 11
fastboot boot skyward-<sha>-thyme-stock-a12.img   # Android 12
fastboot boot skyward-<sha>-thyme-stock-a13.img   # Android 13
```

- **No partition is written** (neither boot nor misc); a reboot restores everything.
- Lands directly in Skyward Recovery, no key combination needed.

### Permanent install (dual-boot)

Choosing "install Skyward into the boot partition" on Skyward's install page writes the recovery into the current slot's boot:

- the stock kernel and header are kept, **only the ramdisk is replaced**, the AVB data is recomputed and the image written back;
- afterwards the phone **boots the system normally and comes up in Skyward with volume-up + power**;
- the rebuild runs on a background thread, so the screen stays responsive.

To install a system from there, turn "flash Skyward again after an install" on in the install page (off by default): when the package is done, Skyward is rebuilt into the new boot, and the recovery is still reachable after a reboot. The row appears only on a phone whose recovery lives in the boot partition. The rebuild is made only where the new system is of the same Android version as the recovery running; where they differ — an Android 13 image installing over an Android 12 system, say — it is left out, and the package's own boot stays: the phone starts its system but has no recovery to reach.

### Going back to stock

A permanent install writes only the current slot's boot. Flashing the stock boot back restores the phone:

```sh
fastboot getvar current-slot          # confirm the slot
fastboot flash boot_a <stock boot.img>
```

If other partitions (vbmeta, misc) were flashed from Skyward as well, flash those back too.

## Building

No Rust toolchain is needed locally: the images are built by GitHub Actions (`.github/workflows/build-thyme.yml`). The inputs are published as releases, not committed:

- `boot.img` from the `stock-boot-a13` release: the Android 13 stock boot (`OS1.0.4.0.TGACNXM`, kernel `4.19.157-perf-g92c089fc2d37`);
- `boot.img` from the `stock-boot-a12` release: the Android 12 stock boot (`V13.0.10.0.SGACNXM`, kernel `4.19.157-perf-g61dd92dde17b`);
- `boot.img` from the `stock-boot` release: the Android 11 stock boot (`V12.5.3`, kernel `4.19.113`).

CI produces one image per line, `skyward-<sha>-thyme-stock-a11.img` / `-a12` / `-a13` (SHA-256 in the build log and the release notes). Each is both the temp-boot image and the carrier of the ramdisk the permanent install and the rebuild after an install need.

For upstream's own build instructions see [kirklin/skyward](https://github.com/kirklin/skyward).

## Credits

- [kirklin/skyward](https://github.com/kirklin/skyward) — upstream
- [venti1112/skyward-hummer](https://github.com/venti1112/skyward-hummer) — lockscreen-credential auto-unlock, saved-WLAN auto-join and root module management are ported from that project; its dual-system feature is not, and a module zip's own script is not run (see the module page)
- TWRP for thyme — reference for the Android 11 HIDL work

## License

[AGPL-3.0-or-later](LICENSE)
