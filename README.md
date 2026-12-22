![Skyward Recovery](assets/hero.jpg)

# Skyward Recovery — 小米 10S（thyme）

[English](README.en.md) | 简体中文

[kirklin/skyward](https://github.com/kirklin/skyward) 向 **小米 10S（thyme，M2102J2SC）** 的移植分支。

> 移植与维护：**钮椰子**（[@niuyezi](https://github.com/niuyezi)）

> **当前适配三代，各一个镜像：** Android 11（MIUI 12.5.3 / 安心 ROM 12.5.3.0，内核 `4.19.113`）、Android 12（MIUI 13 / `V13.0.10.0.SGACNXM`，内核 `4.19.157-perf-g61dd92dde17b`）与 Android 13（澎湃 OS 1.0.4 / `OS1.0.4.0.TGACNXM`，内核 `4.19.157-perf-g92c089fc2d37`）。
> 一个镜像只能带一个内核，WLAN 等 vendor 模块按 vermagic 校验，跨代内核会把模块拒掉（`Exec format error`），所以按代分包；其余版本未适配。

上游 Skyward 面向 Android 13+ 的 A/B 动态分区设备：recovery 有独立分区、AIDL KeyMint、GKI boot。thyme 是 **recovery-in-boot** 设备（没有 recovery 分区），4.19 内核，HAL 全是 HIDL，密钥栈要按本机的重做。下面这些是为这台机器做的适配。

## 本机适配

| 适配 | 说明 |
| --- | --- |
| **固化（Recovery 与系统共存，免电脑）** | 临时启动后在「安装」页一键写进当前槽 boot：用运行中的 ramdisk 现场重建镜像，保留原厂 kernel 与 header，重打 vbmeta 与 AVB footer。重启后正常进系统，音量上 + 电源键进 Recovery，两者共存于一个 boot 分区 |
| **boot-as-recovery 打包** | 一条命令把 Recovery 塞进 boot 镜像的 ramdisk，保留原厂分区大小与 footer 布局 |
| **root 管理器兼容** | Magisk / Magisk Alpha / Kitsune 与 APatch / FolkPatch / Aster 都能用；写回前检测 boot 里已有的管理器，拒绝叠加两种；KernelPatch 家族不走 `kptools repack`（会丢 AVB footer，让 bootloader 回退槽位），改由 recovery 保留 ramdisk/header、只换内核并重打 footer；固化后的 boot 与 Magisk 的 first-stage 链共存，root 不掉 |
| **Wi-Fi** | 固件按手机 fstab 从 modem 分区取（vfat + slotselect），驱动按 `modules.dep` 顺序加载，临时启动也换用原厂内核。另拉起 QRTR nameserver 与 CNSS daemon：4.19 内核上 QCA6390 的 QMI WLFW 服务要靠它们才能被发现，缺了它们固件启动后永不应答，cnss2 便按 `restart_level=SYSTEM` 重启整机 |

## 使用方法

### 临时启动（推荐，零风险）

```sh
# 手机进入 fastboot 模式后，按系统版本选镜像
fastboot boot skyward-<sha>-thyme-stock-a11.img   # Android 11
fastboot boot skyward-<sha>-thyme-stock-a12.img   # Android 12
fastboot boot skyward-<sha>-thyme-stock-a13.img   # Android 13
```

- **不写任何分区**（boot、misc 均不动），重启即恢复原样。
- 直接进入 Skyward Recovery，无需按键组合。

### 固化（双启动形态）

在 Skyward 的「安装」页选择「固化 Skyward 到 boot 分区」，会把 Recovery 写进当前槽的 boot：

- 保留原厂 kernel 与 header，**只替换 ramdisk**，重算 AVB 校验后写回；
- 固化后**正常重启进系统，音量上 + 电源键进 Recovery**；
- 重建在后台线程进行，界面不卡顿。

固化后要从这里刷机，需要在安装页把「刷入系统后重新刷入 Skyward」打开（**默认关**）：刷完会自动把 Skyward 重建进新 boot，重启后仍能进 Recovery。这一项只在 boot 分区里装 Recovery 的机型上出现。重建只在新系统与当前 Recovery 的安卓版本一致时进行；版本不一致（例如用 Android 13 版镜像在 Android 12 系统上刷机）会跳过，保留刷机包自己的 boot——手机能正常开机，但没有 Recovery 可进。

### 恢复原厂

固化只写当前槽的 boot。刷回原厂 boot 即可恢复：

```sh
fastboot getvar current-slot          # 确认槽位
fastboot flash boot_a <原厂 boot.img>
```

如果之前还用 Skyward 刷过别的分区（vbmeta、misc 等），一并刷回。

## 构建

本机无需 Rust 工具链，使用 GitHub Actions 云端构建（`.github/workflows/build-thyme.yml`）。构建输入发布在仓库的 Release 里，不进 git：

- `stock-boot-a13` 的 `boot.img`：Android 13 原厂 boot（`OS1.0.4.0.TGACNXM`，内核 `4.19.157-perf-g92c089fc2d37`）；
- `stock-boot-a12` 的 `boot.img`：Android 12 原厂 boot（`V13.0.10.0.SGACNXM`，内核 `4.19.157-perf-g61dd92dde17b`）；
- `stock-boot` 的 `boot.img`：Android 11 原厂 boot（`V12.5.3`，内核 `4.19.113`）。

CI 每条线产出一个镜像：`skyward-<sha>-thyme-stock-a11.img` / `-a12` / `-a13`（SHA-256 见构建日志与 Release 说明）。每个镜像既是临时启动镜像，也内嵌了固化与刷机后重建所需的 ramdisk。

上游完整构建方式见 [kirklin/skyward](https://github.com/kirklin/skyward) 的 README。

## 致谢

- [kirklin/skyward](https://github.com/kirklin/skyward) — 上游项目（AGPL-3.0-or-later；本分支不因移植其他代码而放松对上游代码的署名与源码义务）
- [venti1112/skyward-hummer](https://github.com/venti1112/skyward-hummer) — 保存锁屏密码自动解锁（提交 `624c28b`）、保存 WiFi 密码自动联网（提交 `6abb7df`）与 root 模块管理（提交 `3119c43`）移植自该项目（GPL-3.0-or-later），界面文案随源码一并移植；未移植其双系统功能，模块 zip 安装不执行模块脚本（见模块页说明）
- TWRP for thyme — Android 11 HIDL 适配参考

## License

[AGPL-3.0-or-later](LICENSE)
