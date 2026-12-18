![Skyward Recovery](assets/hero.jpg)

# Skyward Recovery — 小米 10S（thyme）

[English](README.en.md) | 简体中文

[kirklin/skyward](https://github.com/kirklin/skyward) 向 **小米 10S（thyme，M2102J2SC）** 的移植分支。

> 移植与维护：**钮椰子**（[@niuyezi](https://github.com/niuyezi)）

> **当前适配目标：安心 ROM 12.5.3.0（ANXIN 12.5.3，基于 MIUI 12.5.3 / Android 11，SDK 30）。**
> （目前只针对这一个系统版本做适配，其他版本等待适配。）

上游 Skyward 面向 Android 13+ 的 A/B 动态分区设备：recovery 有独立分区、密钥服务是 AIDL KeyMint、boot 遵循 GKI。thyme 是 Android 11 的 **recovery-in-boot** 设备，4.19 内核，HAL 全是 HIDL。这些差异逐项补齐后，Skyward 才能在这台机器上完整跑起来。

## 与上游不同的功能

| 功能 | 说明 |
| --- | --- |
| **免电脑固化（Recovery 与系统共存）** | 临时启动后，在「安装」页一键把 Recovery 写进当前槽 boot：用运行中的 ramdisk 现场重建镜像，保留原厂 kernel 与 header，重打 vbmeta 与 AVB footer。重启后正常进系统，音量上 + 电源键进 Recovery，两者共存于一个 boot 分区，全程不需要电脑 |
| **无锁屏密码也能解密 Data** | MIUI 在没设密码时仍会写 spblob 并做 Gatekeeper 登记；这里补上 HAT（`default-password` 的三种 stretched 形态都试），CE key 被 KeyMint 硬件包裹时用 `Unwrap::Hardware` 兜底 |
| **修补管理器的安全写回** | 支持 Magisk / Magisk Alpha / Kitsune 与 APatch / FolkPatch / Aster 六种分支；写回前检测 boot 里已有的管理器，拒绝叠加两种；KernelPatch 不再用 `kptools repack` 直接覆盖（会丢 AVB footer 导致 bootloader 回退槽位），改由 recovery 保留 ramdisk/header、只换 kernel 并重打 footer |
| **boot-as-recovery 打包** | 一条命令把 Recovery 塞进 boot 镜像的 ramdisk，保留原厂分区大小与 footer 布局 |
| **TWRP 底座临时启动** | 用 TWRP 的 ramdisk 做底座，绕过原厂 init 的版本校验，`fastboot boot` 直接进 Recovery |
| **Wi-Fi 适配** | 固件按手机 fstab 从 modem 分区取（vfat + slotselect），驱动按 `modules.dep` 顺序加载，临时启动也换用原厂内核。参照同机型可用的移植，还拉起 QRTR nameserver 与 CNSS daemon：4.19 内核上 QCA6390 的 QMI WLFW 服务要靠它们才能被发现，缺了它们固件启动后永不应答，cnss2 便按 `restart_level=SYSTEM` 重启整机。待真机验证 |
| **内置浏览器** | 一个 WPE WebKit 跑在 chroot 沙箱里，以单独的 uid 与 recovery 隔开；运行时首次使用时下载并校验（约 40 MB），页面帧经共享内存送到界面，带地址栏、前进后退、刷新与下载管理。需要网络：Wi-Fi 连上或数据分区解密后可用 |

## 使用方法

### 临时启动（推荐，零风险）

```sh
# 手机进入 fastboot 模式后
fastboot boot skyward-<version>-thyme.img
```

- **不写任何分区**（boot、misc 均不动），重启即恢复原样。
- 直接进入 Skyward Recovery，无需按键组合。

### 固化（双启动形态）

在 Skyward 的「安装」页选择固化，会把 Recovery 写进当前槽的 boot 分区：

- 临时启动镜像内嵌了「原厂第一阶段 ramdisk + Skyward」的组合 ramdisk；
- 固化时读取当前槽 boot 分区，**保留原厂 kernel 与 header，只替换 ramdisk**，重算 AVB 校验后写回；
- 固化后**正常重启进系统，音量上 + 电源键进 Skyward Recovery**；
- 重建在后台线程进行，界面不卡顿。

### 恢复原厂

固化改写了当前槽的 boot 与 vbmeta 校验数据。要恢复原厂，需刷回原厂三件套，否则会卡 LOGO 循环：

```sh
fastboot flash boot boot.img
fastboot flash vbmeta vbmeta.img --disable-verity --disable-verification
fastboot flash misc misc.img
```

## 构建

本机无需 Rust 工具链，使用 GitHub Actions 云端构建（`.github/workflows/build-thyme.yml`）。构建输入（发布在仓库的 Release 里，不进 git）：

- `stock-boot` release 的 `boot.img`：原厂 boot 镜像，提供分区大小与 AVB footer 基准；
- `twrp-base` release 的 `twrp-thyme.img`：TWRP 底座，提供能直接进 Recovery 的 init 与用户空间。

CI 产出**唯一一个镜像文件** `skyward-<sha>-thyme.img`（SHA-256 见构建日志），它既是临时启动镜像，也内嵌了固化所需的 ramdisk。

上游完整构建方式见 [kirklin/skyward](https://github.com/kirklin/skyward) 的 README。

## 致谢

- [kirklin/skyward](https://github.com/kirklin/skyward) — 上游项目（AGPL-3.0-or-later；本分支不因移植其他代码而放松对上游代码的署名与源码义务）
- [venti1112/skyward-hummer](https://github.com/venti1112/skyward-hummer) — 保存锁屏密码自动解锁（提交 `624c28b`）、保存 WiFi 密码自动联网（提交 `6abb7df`）与 root 模块管理（提交 `3119c43`）移植自该项目（GPL-3.0-or-later），界面文案随源码一并移植；未移植其双系统功能，模块 zip 安装不执行模块脚本（见模块页说明）
- TWRP for thyme — 临时启动底座与 Android 11 HIDL 适配参考

## License

[AGPL-3.0-or-later](LICENSE)
