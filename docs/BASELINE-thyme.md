# thyme 基线记录（阶段 0）

记录日期：2026-12-12。来源：交接文档（2026-12-12 版与 2026-12-09 版）与
通用化重构计划的审计结论。本文只记录有出处的数值；没有可靠出处的写
「未记录」，不推测、不补全截断的哈希。

## 系统与底座

| 项 | 值 | 出处 |
|---|---|---|
| A11 基线系统 | 安心 ROM（ANXIN）A11 / V12.5.3.0（MIUI 12.5.3） | 交接文档 |
| A13 基线系统 | Android 13 / OS 1.0.4（`thyme_images_OS1.0.4.0.TGACNXM_13.0`） | 交接文档 |
| A13 底座 | Release `twrp-base` 的 `twrp-thyme-a13.img`，SHA-256 `4f2dc9b09fd82c828928b09e75f6480a2ad99460a857580a87cfe98f45c6a64e` | 交接文档；`build-thyme.yml` 的 `base_sha256` 默认值与 `BASE_SHA256` |
| A11 旧底座 | 同 tag 下 `twrp-thyme.img`（134,217,728 B），仅作回退；SHA-256 未记录 | 交接文档 |
| 原厂 boot | Release `stock-boot` 的 `boot.img`（201,326,592 B），SHA-256 `bfddf26ca3552eacaeeeb4c73f2cf9042443f578eaeb90d2a043a422f08b283a`；实为 **Android 11 / V12.5.3.0.RGACNXM**（header v3，OsVersionPatch 11.0.0/2021-05，prop.default 指纹 `Xiaomi/thyme/thyme:11/RKQ1.200826.002/V12.5.3.0.RGACNXM`），不是交接文档所称 OS 1.0.4 | 2026-12-12 下载 Release 资产本地 `sha256sum` + `skyward-pack list/cat` 核对 |

原厂 boot 的 SHA-256 已于 2026-12-12 从 Release 资产下载核实并写入
`build-thyme.yml` 的 `BOOT_SHA256` 与本表；校验是硬失败（不是
warning），手动触发可用 `boot_sha256` 输入覆盖。注意该 boot 是 A11
代际（V12.5.3.0），stock 腿以 A11 原厂 kernel/ramdisk 为底服务
A11–A13，解密服务运行时从已安装系统取；A13 官方系统上真机是否
闭环仍待验收。

两个 Release 输入（`stock-boot`、`twrp-base`）是构建输入、标为
prerelease，CI 直链依赖，**不可删**。

更新（2026-12-22）：`twrp-base`（`twrp-thyme-a13.img`、`twrp-thyme.img`）
已删除——原厂底迁移后 `build-thyme.yml` 不再引用它，A17 那条腿也用
ROM 自带的 TWRP ramdisk，不依赖第三方底座资产。`stock-boot` 仍是
`stock-a11` 腿的底座输入（`stock_tag: stock-boot`），保留。

## 已知镜像与 CI

| 项 | 值 | 出处 |
|---|---|---|
| A11 时期镜像 | 提交 `ed7a43b`，156,868,672 B，SHA-256 `5a28c61d8dc91108b6bbdbc6fb6b9641f14ae8d1f0c6cb25e95f5d64743e89bd` | 交接文档（2026-12-09） |
| 对应 CI | GitHub Actions `build-thyme.yml` CI #169，两阶段（tools + pack）成功 | 交接文档（2026-12-09） |
| v20 镜像 | SHA-256 前缀 `7e012719…`（完整值未记录） | 重构计划 §7 阶段 0 |
| A11 基线镜像 | SHA-256 前缀 `2992847b…`（完整值未记录） | 重构计划 §7 阶段 0 |
| A11 发布基线 | `skyward-220e252-thyme-A11`，已发 GitHub Release；用户真机测 root 修补、WiFi、data 解密、触摸、震动五项基本完美 | 用户 2026-12-12 确认 |
| 本轮重构起点 | 分支 `skyward/km-variants-and-socket`，HEAD `1f040a3` | 交接文档与本地克隆核对一致 |

产物命名（原厂底迁移后，双腿区分）：原厂腿
`skyward-<sha7>-thyme-stock-a11-13-tempboot.img`（工件
`skyward-thyme-stock-a11-13`），旧 TWRP 腿
`skyward-<sha7>-thyme-legacy-twrp.img`（工件
`skyward-thyme-legacy-twrp`），各带 `SHA256SUMS`，保留 30 天；
tools 工件保留 1 天。迁移前的单产物名 `skyward-<sha7>-thyme.img`
不再产出。

## 原厂底迁移（A11–A13 官方，2026-12-12 本轮）

方向：不用 TWRP 底包，原厂固件为底；旧 TWRP 腿只作回退，真机验收
闭环后单独提交删除。本轮只做 A11–A13 官方；A14–A16、A17 仅留可
扩展位（`[stock] group` 命名如 `a14-16`/`a17`，schema 校验形状不
限于已服务组），不宣称兼容、不出包。

- **打包（skyward-pack）**：`--as-boot` 做实为 prop 策略的开关——
  原厂 boot 打包必须明说，legacy 底、非 boot 分区、无 first_stage
  的 ramdisk 一律拒绝；recovery prop（`ro.secure=0` 等）只写
  ramdisk 的 `prop.default` 且每行恰一次、BUILD_VERSION 三行删除
  待运行时按已安装系统填，`first_stage_ramdisk/` 内不碰。依据是
  系统启动在读 prop 前 switch root 到 first stage、prop 取自系统
  分区；该依据的前提（first stage 在场）由打包器强制，shim 形态
  下由 shim 原样转交原厂 init 保持。工具箱识别的 `ro.twrp.*` 三
  行保留为兼容层（版本写 Skyward 自己的），与底座无关。
- **临时镜像**：`--as-recovery` 删 first_stage 使原厂 init 进
  Recovery，必须 `--tight`、禁止 `--embed`（差集表达不了删除，
  固化会留一台只进 Recovery 的手机），header 自动打自有标记
  `skyward.tempboot=1`；原厂底上禁止伪造 legacy 的 `twrpfastboot`，
  固化镜像禁止带 tempboot 标记。`--tight` 的既有后果：临时镜像
  不带 Magisk/KPatch 安装包（legacy 腿带）。
- **CI 双腿**：`stock-a11-13` 腿无 `base_asset`、不下载 TWRP 底，
  只用原厂 boot 打临时镜像并回读校验（tempboot 标记、无
  first_stage、无 env 差集、`ro.secure=0`）；`legacy-twrp` 腿为
  原有形态（`--twrp-base --embed`，可固化）。两腿共用原厂 boot
  输入（legacy 腿取 kernel/分区大小/rollback/差集基准），其
  SHA-256 已核实并钉住（见上），硬校验不放宽；A11/A12/A13
  各自的原厂 boot 与 SHA 同样未核实，不编造、不预设三腿，核实
  一份加一腿。
- **`[stock]` schema**：泛化为 `partition`（默认 `recovery`，
  thyme 将来写 `boot`）+ `sha256`（旧拼写 `recovery` 仍可读）+
  `group`；`skyward-pack stock` 按配置分区名从完整包取该分区并
  核 SHA。`devices/thyme.toml` 暂不写 `[stock]`——完整包与 boot
  SHA 未核实前不命名，配置测试钉住这一点。
- **mikona vendor_boot 评估（不采用于 A11–A13 官方）**：
  skyward-mikona 给 thyme 类原生 A17 做了 vendor_boot 镜像解析
  （bootimg vendor header v3/v4、dtb 保留、单 ramdisk fragment）、
  vendor_boot overlay 与 sepolicy permissive 标记。但交接的分区
  布局是 recovery 在 boot ramdisk、无独立 recovery、无 init_boot，
  vendor_boot 分区是否存在未经证实，**不假设**；官方 A11–A13 以
  boot 为底已足够，vendor_boot 支持不在本轮可改文件内（需动
  skyward-bootimg），将来 a17 腿若有分区实证再评估。其 WiFi 的
  `chown system:wifi /data/vendor/wifi` 是已确认弄坏系统 WiFi 的
  操作，**绝不照搬**，内存罩 fail-closed 不变（见红线）。
- **shim 本体已落地（未真机证明）**：`crates/skyward-init-shim`
  静态 aarch64（本地 559K、无 PT_INTERP，CI tools 构建并携带，
  暂不打包固化腿）。判定：`skyward.tempboot=1` / misc BCB
  boot-recovery|fastboot|rescue / `androidboot.mode=recovery` /
  `force_normal_boot=0` → 藏 first_stage 后 exec 原厂
  `system/bin/init`；其余（含读不到）→ 原样 exec 原厂 init 进
  系统。判定纯函数 6 单测。**未实测**：组合键时 bootloader 传
  什么标记、misc 是否有 BCB、藏 first_stage 后原厂 init 是否按
  recovery 走、Magisk 改 `init` 与 shim 同位共存顺序；三入口
  cmdline/BCB 记录与固化三入口各两次验收前，原厂腿仍只有临时
  镜像形态，不宣称可固化。本地已用核实过的原厂 boot 试打包
  stock 临时镜像并回读校验（见 implement.log）。
- **运行时标记已改读自有标记**：临时/固化判定读
  `skyward.tempboot=1`，legacy 腿的 `twrpfastboot` 仍认（任一
  标记即临时启动），纯函数在 `skyward-config::ramdisk::
  permanent_start` 并有单测。原厂临时镜像不再被当固化启动。
  3. 原厂 ramdisk 清单（servicemanager/hwservicemanager/adbd/
     logd/init.rc 服务定义/sepolicy）与已安装系统 keystore2 来源
     等运行时换底项不在本轮文件范围内，按 STOCK-BASE 审计的
     阶段划分另行落地、真机验收。

## 红线

- A11 基线不回归：以已发布 Release `skyward-220e252-thyme-A11`
  为准（root 修补 / WiFi / data 解密 / 触摸 / 震动五项真机基本
  完美），重构与换底不得使任一项退步；解密两条路（hardware-only
  首试、令牌链）都保留。原厂腿验收须与此基线逐项对比，legacy
  腿在原厂腿闭环前保留即为此故。
- 绝不 `chown`/`chmod`/写入系统真实 `/data/vendor/wifi*`：属主被改或残留
  root 属主 socket 会让系统 `wpa_supplicant`（uid wifi 1010）绑不了控制
  socket，系统 WiFi 报废、只能格式化 data 恢复。罩不上 tmpfs 就不起
  WLAN（fail-closed）。
- 真机只 `fastboot boot` 临时启动；未经同意不写任何分区；固化只写当前
  槽，绝不双槽同写。
- 不在活 Recovery 里再跑 `recovery` 子命令取日志。
- 不用其他版本的 boot / Magisk 补丁 boot 临时启动（会打乱 WLAN/系统
  状态）；要 root 用当前系统自己的 boot 打补丁。
- 诊断探针结论拿到后必须删掉，不留常驻探针。
- 每次真机 WLAN 测试后重启进系统验 WiFi 正常，才算闭环。
