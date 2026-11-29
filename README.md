# Skyward Recovery — Xiaomi 10S (thyme) Android 11 移植

[English notes at the bottom](#english-notes)

本仓库是 [kirklin/skyward](https://github.com/kirklin/skyward) 向 **小米 10S（thyme，M2102J2SC）** 的移植分支，目标系统为基于 Android 11（MIUI 12.5.3 / ANXIN ROM，SDK 30）的官方包。

上游 Skyward 面向 Android 13+ 的 A/B 动态分区设备（recovery 独立分区、AIDL KeyMint、GKI boot）。thyme 是 Android 11 的 **recovery-in-boot** 设备：没有独立 recovery 分区，recovery 与系统共用 boot 分区，HAL 全部是 HIDL（keymaster@4.0、boot@1.0/1.1、gatekeeper@1.0）。本分支把这些差异逐项补齐。

## 当前状态

| 功能 | 状态 |
| --- | --- |
| 临时启动（`fastboot boot`，免改 misc，直接进 Recovery） | ✅ 可用，基于 TWRP ramdisk 底座 |
| 触摸 / 显示 / 60Hz 刷新 | ✅ 正常（雪花条纹已修复） |
| 时钟避开左上角挖孔 | ✅ `clock_x_dp = 65.7`、`clock_y_dp = -3.0` |
| 槽位（slot）读取 | ✅ HIDL boot@1.0/1.1 回退 + `ro.boot.slot_suffix` |
| Data 解密 | ✅ HIDL keymaster@4.0，真机验证通过（qseecomd 11 线程） |
| exFAT U 盘 | ✅ 启动时加载 vendor 的 `exfat.ko` |
| Wi-Fi | ⏸ 显示但禁用（`[wlan] disabled = true`） |
| 90Hz 刷新率 | ⏸ 按需求暂缓，当前锁定 60Hz |

## 与上游的主要差异

- **binder 头**：`parcel.rs` 的 AIDL 头从 `RECO` 改为 AOSP 标准的 `SYST`，修复 Android 11 上所有 binder 调用返回 `BAD_TYPE (-2147483647)` 的问题。
- **Data 解密**：新增 `skyward-crypto/src/keymaster.rs`，实现 HIDL `android.hardware.keymaster@4.0::IKeymasterDevice` 客户端（plain union KeyParameter 布局），`keymint.rs` 中以 `KeyMint` 枚举统一 AIDL KeyMint（新设备）与 HIDL keymaster（本机）两条路径。**根因修复**：`keys.rs` 启动 qseecomd 前先把 `/dev/qseecom` 置为 `system:drmrpc 0660`、`/dev/ion` 置为 `system:system 0644`，否则降权后的 qseecomd 无法注册 listener，任何合法 blob 都报 `-33 INVALID_KEY_BLOB`。
- **槽位读取**：`skyward-vab/src/boot.rs` 支持 HIDL boot@1.0/1.1/1.2，低版本回退读 `ro.boot.slot_suffix`。
- **服务发现**：`skyward-programs/src/secure.rs` 的密钥服务查找同时尝试 AIDL `android.hardware.security.keymint` 与 HIDL `android.hardware.keymaster`，并为 HIDL 场景拉起 hwservicemanager。
- **设备配置**：`devices/thyme.toml` — 60Hz 刷新、时钟避开挖孔、exFAT 模块加载、Wi-Fi 禁用、面板/触摸/背光节点按本机修正。
- **打包**：`skyward-pack recovery --twrp-base` 以第三方 recovery 的 ramdisk 为底座（见下）。

## 临时启动（推荐用法）

本机没有独立 recovery 分区，`fastboot boot` 官方风格的镜像会被小米原厂 init 带回系统：原厂 init 会校验系统版本，发现 boot 里不是它写的 recovery 就 `skip recovery, retry reboot`，直接启动系统（实测移除 `first_stage_ramdisk` 也无效，init 仍会挂载真实 system 分区并 switch_root）。

因此本分支以 **TWRP 的 ramdisk 为底座**构建：底座自带 AOSP 原版 init，能按 bootloader 的 flag 区分 recovery 启动与系统启动，`fastboot boot` 直接进 Recovery。打包时只把 `system/bin/recovery` 换成 Skyward 二进制，并加入 Skyward 自己的文件（字体、配置、system-init、自携带镜像），底座的其余 init/sepolicy/库保持不变。

```sh
# 手机进入 fastboot 后
fastboot boot skyward-thyme.img
```

- **不写任何分区**（boot_a、boot_b、misc 均不动），重启即恢复原样。
- 临时启动默认直接进入 Skyward Recovery，无需按键组合。
- 底座是 `twrp-base` release 里的 `twrp-thyme.img`（构建输入，非最终产物）。

### 固化（可选）

需要免电脑启动时，可在 Skyward 的「安装 → 固化 Skyward 到 boot 分区」把镜像写入**另一个槽**（保留系统所在槽），从「系统」页切回系统即可。这样两个槽一槽系统、一槽 Recovery，适配同版本 Android 的任意 MIUI 12.5.3 系统。

## 构建

本机无 Rust 工具链，使用 GitHub Actions 云端构建（`.github/workflows/build-thyme.yml`，push 到 master 自动触发；也可在 Actions 页手动 Run workflow）。

构建输入（均在 release 里，不进 git）：

- `stock-boot` release 的 `boot.img`：原厂 boot 镜像，提供分区大小与 AVB footer 基准。
- `twrp-base` release 的 `twrp-thyme.img`：TWRP 底座，提供能直接进 Recovery 的 init 与用户空间。

打包命令（CI 内执行）：

```sh
tools/skyward-pack recovery \
  --stock stock/boot.img \
  --twrp-base base/twrp.img \
  --binary tools/skyward \
  --system-init tools/system-init \
  --config devices/thyme.toml \
  --font resources/fonts/MiSansVF.ttf \
  --mono resources/fonts/KirkMono-Regular.ttf \
  --mono-license resources/fonts/KirkMono-OFL.txt \
  --partition boot --embed \
  --out out/skyward-thyme.img
```

`--twrp-base` 取底座的 ramdisk，把 `system/bin/recovery` 换成 Skyward 并加入 Skyward 文件；`--embed` 让镜像把自身（含 AVB footer）gzip 后塞进 ramdisk 的 `skyward/self.img.gz`，供「安装 → 固化」写回 boot 分区。

产物只有一个 `.img`（Actions Artifacts 里的 `skyward-thyme`）；其 SHA-256 打印在构建日志里。

上游完整构建方式见 [kirklin/skyward](https://github.com/kirklin/skyward) 的 README。

## 致谢

- [kirklin/skyward](https://github.com/kirklin/skyward) — 上游项目
- TWRP for thyme — 临时启动底座与 Android 11 HIDL 适配参考

## License

[GPL-3.0-or-later](LICENSE)

---

## English notes

This fork ports [kirklin/skyward](https://github.com/kirklin/skyward) to the **Xiaomi 10S (thyme)** running Android 11 (MIUI 12.5.3 / ANXIN ROM, SDK 30).

thyme is a recovery-in-boot device on Android 11 with HIDL-only HALs (keymaster@4.0, boot@1.0/1.1), unlike the AIDL / dedicated-recovery devices upstream targets. Key changes:

- AIDL binder header fixed to AOSP `SYST` (upstream `RECO` caused `BAD_TYPE` on every call).
- HIDL `keymaster@4.0` client added for data decryption, unified behind a `KeyMint` enum with the AIDL path. **Root cause fixed**: before starting qseecomd, `keys.rs` sets `/dev/qseecom` to `system:drmrpc 0660` and `/dev/ion` to `system:system 0644`; otherwise the demoted qseecomd cannot register its listener and every valid blob returns `-33 INVALID_KEY_BLOB`.
- HIDL boot control fallback (`ro.boot.slot_suffix`) for slot detection.
- Key service discovery tries AIDL keymint first, then HIDL keymaster, and starts hwservicemanager when needed.
- `devices/thyme.toml`: 60 Hz panel, clock past the camera hole (`clock_x_dp = 65.7`, `clock_y_dp = -3.0`), the vendor `exfat.ko` loaded at start, Wi-Fi shown but disabled.
- `skyward-pack recovery --twrp-base`: builds on a third-party recovery's ramdisk.

**Temporary boot** (recommended, no partition is written, lands straight in the recovery):

```sh
fastboot boot skyward-thyme.img
```

Xiaomi's stock init checks the system's version and, finding no match for a recovery it did not write, skips the recovery and starts the system -- `fastboot boot` of a stock-style image bounces into the system, and dropping `first_stage_ramdisk` does not help (init still mounts the real system and switches root to it). Building on a TWRP ramdisk base, whose AOSP init tells a recovery start from a system start by the bootloader's own flags, boots straight into Skyward. Only `system/bin/recovery` is replaced with the Skyward binary and Skyward's own files are added; the base's init, sepolicy and libraries stay.

Status: temp boot (straight into the recovery), touch/display/60 Hz, slot reading, data decryption (HIDL keymaster, verified on device) and exFAT USB drives all work; Wi-Fi is shown but disabled; 90 Hz is deferred by request. Optionally the image writes itself into the other slot from the install page, keeping the installed system in the slot it runs from.
