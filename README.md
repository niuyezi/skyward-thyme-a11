![Skyward Recovery](assets/hero.jpg)

# Skyward Recovery — 小米 10S（thyme）

[English](README.en.md) | 简体中文

[kirklin/skyward](https://github.com/kirklin/skyward) 向 **小米 10S（thyme，M2102J2SC）** 的移植分支。

> **当前适配目标：安星 ROM 12.5.3.0（ANXIN 12.5.3，基于 MIUI 12.5.3 / Android 11，SDK 30）。**
> （目前只针对这一个系统版本做适配，其他版本等待适配。）

上游 Skyward 面向 Android 13+ 的 A/B 动态分区设备：recovery 有独立分区、密钥服务是 AIDL KeyMint、boot 遵循 GKI。thyme 是 Android 11 的 **recovery-in-boot** 设备，4.19 内核，HAL 全是 HIDL。这些差异逐项补齐后，Skyward 才能在这台机器上完整跑起来。

## 针对 thyme / 安星 12.5.3.0 的适配

| 差异 | 适配方式 |
| --- | --- |
| 无独立 recovery 分区，recovery 打包在 boot 镜像的 ramdisk 里 | `skyward-pack recovery --as-boot --partition boot`，以原厂 boot.img 为基准构建，保留原厂分区大小与 AVB footer 布局 |
| 原厂 init 校验系统版本，`fastboot boot` 官方风格镜像会被带回系统 | 以 TWRP 的 ramdisk 为底座构建临时启动镜像：底座的 AOSP init 按 bootloader 的 flag 区分启动路径，`fastboot boot` 直接进 Recovery |
| HAL 全部是 HIDL（keymaster@4.0、boot@1.0/1.1、gatekeeper@1.0） | 新增 HIDL `keymaster@4.0` 客户端（plain union KeyParameter 布局），与 AIDL KeyMint 统一在 `KeyMint` 枚举后；槽位读取走 HIDL boot@1.0/1.1 并回退 `ro.boot.slot_suffix`；密钥服务发现先试 AIDL 再试 HIDL，并为 HIDL 拉起 hwservicemanager |
| 降权后的 qseecomd 无法注册 listener，任何合法 blob 报 `-33 INVALID_KEY_BLOB` | 启动 qseecomd 前把 `/dev/qseecom` 置为 `system:drmrpc 0660`、`/dev/ion` 置为 `system:system 0644` |
| Android 11 上所有 binder 调用返回 `BAD_TYPE (-2147483647)` | `parcel.rs` 的 AIDL 头从 `RECO` 改为 AOSP 标准的 `SYST` |
| 电脑只认厂商 USB ID 的复合设备 | MTP 规则使用厂商 ID `0x2717:0xff68` 的 `mtp,adb` 复合配置，adb 与 MTP 并存；修复了 adbd 永不启动的死条件触发器 |
| 内核 4.19，早于 GKI，模块全在 vendor 分区 | 按需加载 vendor 的 `exfat.ko`（exFAT U 盘）；面板与触摸驱动内建，无需预载 |
| 震动马达为 Awinic aw8697 | 从驱动的 `f0_value` 读共振频率，按频率合成点击与熄屏双击的波形样本，经 force-feedback 接口播放 |
| 面板在 90Hz 下半屏出现雪花条纹（dtbo 所致） | 锁定 60Hz |
| 挖孔在左上角，压住默认时钟位置 | `clock_x_dp = 65.7`、`clock_y_dp = -4.0`，时钟避开挖孔 |
| 分区名一律带槽位后缀（只有 `boot_a`/`modem_a`，没有 `boot`/`modem`） | 所有分区路径都按 `Slot::suffix()` 拼接，不再用裸名字 |
| modem 分区是 vfat，挂在 `/vendor/firmware_mnt` | Wi-Fi 固件按手机自己的 `fstab.qcom` 挂载后读取，SELinux 标签被内核拒绝时自动去标签重挂 |

设备差异集中在 [`devices/thyme.toml`](devices/thyme.toml)。

## 与上游不同的功能

| 功能 | 说明 |
| --- | --- |
| **免电脑固化（双启动）** | 临时启动后，在「安装」页一键把 Recovery 写进当前槽 boot：用运行中的 ramdisk 现场重建镜像，保留原厂 kernel 与 header，重打 vbmeta 与 AVB footer。重启后正常进系统，音量上 + 电源键进 Recovery，两者共存于一个 boot 分区，全程不需要电脑 |
| **无锁屏密码也能解密 Data** | MIUI 在没设密码时仍会写 spblob 并做 Gatekeeper 登记；这里补上 HAT（`default-password` 的三种 stretched 形态都试），CE key 被 KeyMint 硬件包裹时用 `Unwrap::Hardware` 兜底 |
| **多用户 / 手机分身逐个解密** | 解密后按用户逐个询问解锁，不再只处理机主 |
| **修补管理器的安全写回** | 支持 Magisk / Magisk Alpha / Kitsune 与 APatch / FolkPatch / Aster 六种分支；写回前检测 boot 里已有的管理器，拒绝叠加两种；KernelPatch 不再用 `kptools repack` 直接覆盖（会丢 AVB footer 导致 bootloader 回退槽位），改由 recovery 保留 ramdisk/header、只换 kernel 并重打 footer |
| **boot-as-recovery 打包** | 一条命令把 Recovery 塞进 boot 镜像的 ramdisk，保留原厂分区大小与 footer 布局 |
| **TWRP 底座临时启动** | 用 TWRP 的 ramdisk 做底座，绕过原厂 init 的版本校验，`fastboot boot` 直接进 Recovery |
| **Wi-Fi 适配** | 固件按手机 fstab 从 modem 分区取（vfat + slotselect），驱动按 `modules.dep` 依赖顺序加载；缺平台设备时不加载，避免把内核拖崩 |

## 当前状态

| 功能 | 状态 |
| --- | --- |
| 临时启动（`fastboot boot`，免改 misc，不写任何分区） | ✅ 真机验证 |
| 固化（安装页一键写回 boot，双启动形态） | ✅ 真机验证 |
| 触摸 / 显示 / 60Hz 刷新 | ✅ |
| 时钟避开挖孔 | ✅ |
| 槽位（slot）读取 | ✅ |
| Data 解密（主用户锁屏密码） | ✅ 真机验证 |
| Data 解密（无锁屏密码） | ✅ 真机验证 |
| USB：MTP 文件传输 + adb 并存 | ✅ 真机验证 |
| exFAT U 盘 | ✅ |
| 震动（aw8697 波形合成 + 固件加载） | ✅ 真机验证 |
| Magisk 系修补（Magisk / Alpha / Kitsune） | ✅ 真机验证 |
| KernelPatch 修补（APatch / FolkPatch / Aster） | 🟡 已实现，待真机验证 |
| 多用户 / 手机分身解密 | 🟡 已实现，待真机验证 |
| Wi-Fi | 🟡 已实现，待真机验证 |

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

- [kirklin/skyward](https://github.com/kirklin/skyward) — 上游项目
- TWRP for thyme — 临时启动底座与 Android 11 HIDL 适配参考

## License

[GPL-3.0-or-later](LICENSE)
