# Qlink Phase 2 工程修复与本地验证交接报告

> **状态**：Phase 2 代码修复、独立安全审计、签发边界梳理与两点式 E 盘本地回归已全部完成，**已在推送/云构建/发布门禁前自动暂停，等待人工审批**。  
> **集成工作树**：`E:\Qlink-Integration`（分支 `integration/phase2-0101`）  
> **基线祖先**：`v2.3.2`（`426926e`）→ `quality/qlink-0101`（`391bad8`）  
> **代码冻结提交**：`0e63776af5195174c8ebd528d54ea11bce7c53bb`（短 SHA：`0e63776`）  
> **版本号**：保持 `2.3.2` 未变更；7 项性能实验开关与 `QLINK_NVENC_ROI` 保持默认关闭；VDD 保持可选默认关闭。

---

## 一、工作树保护、提交链与隔离核验

### 1.1 `integration/phase2-0101` 提交链
1. `d207ca8` — `chore(evidence): seal Qlink-Quality-1231 artifacts before integration`  
   修复 `E:\Qlink-2.1.0` 指向 `E:\GPT改动分支\*` 的旧 worktree 指针（全程零 `git worktree prune`），并在 `docs/evidence/quality-1231-sealed/` 完整封存 `Qlink-Quality-1231` 的 6 份独有脚本/报告与 `quality-1231-dirty.patch`（共 10 个封存文件，2,786 行）。
2. `d7b9f53` — `chore(phase2): integrate M1-M4 security, update trust, DXGI TDR, UI/handover fixes and M4-CI workflow`  
   集中合入 M1–M4 与 M4-CI 全部核心修复（88 个文件，+9,547 / -578）。
3. `0e63776` — `fix(gate2): guard iOS lifecycle observers on macOS, fix update_http stall timeout, App.tsx TDZ and src-tauri DACL/SID`  
   Gate 1/2 冷启动深度复查捕获并清零 4 个会阻断 Windows/macOS CI 的真实缺陷 + 1 处 `clashing_extern_declarations` 警告，并同步更新安全审计报告中的验证状态。

### 1.2 原始仓库与目录零损核验
在冻结前逐仓核验状态，确认全部原始分支与资料完好无损：

| 目录 | 当前分支 | HEAD | 工作树状态 | 结论 |
| :--- | :--- | :---: | :--- | :--- |
| `E:\Qlink-Integration` | `integration/phase2-0101` | `0e63776` (+本报告) | 干净 | 唯一集成与验证工作树 |
| `E:\Qlink-2.1.0` | `main` | `426926e` | `dirty=0` | 主仓只读原样保留 |
| `E:\Qlink-2.1.0\results\qa1` | `quality/qlink-0101` | `391bad8` | `dirty=0` | Codex 交棒基线原样保留 |
| `E:\GPT改动分支\Qlink-Repair-Phase12` | `qlink-repair-phase12-local` | `b260472` | `dirty=1`（原 `?? tmp/`） | 原样未触碰 |
| `E:\GPT改动分支\Qlink-Quality-1231` | `quality/qlink-1231` | `21ea97b` | `dirty=9`（原脏文件） | 原样未触碰，独有产物已封存并入 |

- **严格隔离**：无关旧目录 `Qlink-Lighthouse` 与 `Qlink-2.1.0-dev` 全程零读取、零引用、零触碰。
- **E 盘缓存限定**：`CARGO_HOME`、`CARGO_TARGET_DIR`、`npm_config_cache`、`TEMP/TMP/TMPDIR` 及离线密钥目录均严格位于 `E:\qlink-cache\`。
- **零外部发布动作**：未执行任何 `git push`、未触发任何 GitHub Actions、未合并 `main`、未改动线上阿里云/CF 服务器、未生成安装包。

---

## 二、十项未闭环问题处理进展与真机边界台账

> **口径红线**：严格区分 **代码已修复**、**本地已验证（CPU/单测/静态合同/本机回环）** 与 **待云构建/待真机验证**，绝不把单元测试通过率等同于真实性能或真机验收通过。

| 编号 | 问题项 | Phase 2 落地修复 | 本地已验证证据 | 剩余待验证项（云 CI / 真机） | 当前状态 |
| :---: | :--- | :--- | :--- | :--- | :--- |
| **#1** | **账户安全及设备授权一致性** | 新增 `ForceDisconnect`(tag 9)/`AllowControlSync`(tag 10) 与 `ConnectRequest` Ed25519 PoP(tags 13/14，先验原始 `target_device_id` 再解析 `short_id` + 5m 窗口 + 20k 防重放 + `QLINK_REQUIRE_SIGNATURE` 平滑开关)；补齐 `ActiveViewerSessionRegistry::{evict_all, evict_viewer}`、`hub_control_revoked`、`HostSessionHub`/`mobile_host` 驱逐；对齐 `deploy/cf-hub` DO SQLite 会话/PoP/撤销并清除 `typeflow.l.cd`；产出 `docs/SECURITY_PRIVACY_AUDIT.md` | `session_revocation_pop_e2e` 2/2、`connect_request_pop_signing_and_tamper_rejection` 1/1、`host::relay_negotiation_tests` 2/2、`session_hub` 6/6、`mobile_host` 5/5、`cf-hub` 10/10（真 SQLite + WebCrypto） | 跨真实广域网多端在线实时踢出验证；生产切换 `QLINK_REQUIRE_SIGNATURE=true` 需待存量端升级 | **代码闭环 / 本地与 E2E 已验 / 待真机多端复测** |
| **#2** | **Windows GPU 异常恢复及跨显卡兼容性** | 编译并补测 `9d729c3`/`71e5ced`；在 `qlink-win-codec` (`lib.rs`, `nvenc.rs`, `amf.rs`, `onevpl.rs`)、`qlink-host-win/capture.rs` 与 `qlink-viewer-win/presenter.rs` 补齐显式 `DXGI_ERROR_DEVICE_REMOVED`/`DEVICE_RESET`（区分良性 `DXGI_STATUS_OCCLUDED`）与有界重建恢复 | `dxgi_tdr_tests` 2/2、`nvenc`/`amf`/`onevpl` TDR 分类单测 3/3、`capture_probe_tests` 1/1、`presenter` TDR 预算单测 1/1、`decode_session` 12/12、`gpu_convert` 1/1 | `ROG`（Ryzen 9 5900HX + RTX 3060）实机锁屏/唤醒/TDR/双显卡桥验收；**硬件边界：无第二台 Windows PC 及第三厂商独显** | **代码闭环 / 本地逻辑已验 / 待 ROG 真机实测** |
| **#3** | **高分辨率、高刷新率的持续表现** | 对齐合入 `Qlink-Quality-1231` 独有 `color/reference_tests.rs`、`examples/color_cost.rs`、`scripts/compare-color-cost.py`、`scripts/measure-quality-pair.py`、`docs/QUALITY_VALIDATION_1231.md`；保持 7 项实验开关与 `QLINK_NVENC_ROI` 默认关闭 | `color::reference_tests` 6/6 + `offline_bt` 3/3；`compare-color-cost.py --verify-only` 本机 AVX2 8/8 + 标量 8/8 全过 | 四端真实 4K/2K @ 60/120Hz 连续 30 分钟画质、功耗、温控与资源归零验收 | **色彩与基准工具已对齐验证 / 真机高分高刷待验** |
| **#4** | **更新可信性、签名、升级和数据保护** | 离线生成 Ed25519 发布根密钥对（私钥严格存放在仓库外 `E:\qlink-cache\offline-keys\qlink-update-root.key`），四端编译期固化公钥 `a31fe0610fffabdd5970c1721163ac68fbaaeac1ddde6485d0c33ddf0fb4fe13`；新增 `scripts/update-root-tool.py`；将 `WinVerifyTrust` 纳入 Cargo `commercial-authenticode` 特性（默认关闭）；改造桌面回滚槽与远程更新为严格 DACL + 非重解析点 + SHA-256 校验（移除 `%TEMP%`）；修复 `update_http.rs` 流停滞超时与 `remote_update.rs` RAII 标志位；核验 `Qlink-Android-2.3.2.apk` 证书指纹；产出 `docs/RELEASE_SIGNING_BOUNDARIES.md` | `update_trust` 6/6、`update_http` 8/8、`remote_update` 17/17、`src-tauri` 更新/回滚 6/6（全 24/24）、`commercial-authenticode` 特性三 crate 编译 0 警告、`check_update_release_trust.py` 70 条生成 + 10 文件根一致、`update-root-tool.py self-test`、`test-android-release-signature.py`、`Compliance-Agents-DeadRules` 0 违规 | Android/Apple 云端原生编译测试；旧版 `v2.3.2` 真机升级/断网中断恢复/数据零丢失验收；**商业 OS 签名证书缺失边界如实披露** | **信任链与防卡死代码闭环 / 本地已验 / 待云构建与真机升级验收** |
| **#5** | **macOS 第 15 轮构建失败的根因** | 保留 `ad9d70a` 的 macOS 6 阶段拆分；在 `.github/workflows/repair-verify-only.yml` 补充 `CARGO_BUILD_JOBS=2`、`-jobs 2 -parallelizeTargets NO COMPILER_INDEX_STORE_ENABLE=NO`、构建前后 `hw.ncpu`/`vm_stat`/`df -h` 诊断摘要、`xcresult` `if: always()` 上传与 `verify/qlink-phase2-*` 分支触发；**Gate 2 捕获并修复 `QlinkBridge.swift` 未包裹 `#if os(iOS)` 的 `UIApplication` 引用（否则必导致 `QlinkMac` 编译失败）** | macOS 18 项 XCTest 与源码名 100% 对齐；`QlinkMac`/`QlinkCore` 头文件 `cmp` 字节级一致；`check_vt_setup.py` 11 项接线检查全过 | 需经您批准后触发**唯一一次**四端云端纯验证构建（`macos-26-intel` 实跑 Universal + 18 XCTest `xcresult`） | **已硬化并发限流与编译阻塞 / 待单次云验证实跑闭环** |
| **#6** | **iPad 等待和 Android 首次显示慢** | 编译并补测 `03d5dd0`/`70e6ea1`；新增 5G 蜂窝直连失败按允许策略升级中转单测与移动端过期拨号/切网恢复单测；确认 Android 工作流 145 `@Test`（含 `DecoderAttemptBindingTest`、`KeyframeQueueTest`）与源码精确匹配 | `cellular_retry_escalates_to_relay_only_when_allowed_and_not_offline_or_rejected` 1/1、`stale_mobile_rendered_fps_and_dial_escalation_rules` 1/1、`startup::tests` 7/7、`startup_e2e` 1/1、`apple_candidate_contracts` 4/4 | Android 云 NDK 27 + 145 JUnit；真机同条件复测 iPhone(42s/5G)、iPad(切网 >41s) 与 Android(首屏 ~67s)（原 iPad/Android 录屏本机未见，将建独立实测证据） | **代码已补测 / 待云构建与三端真机实测** |
| **#7** | **Android 偶发退出及状态恢复** | 验证并固化 `70e6ea1`（早期帧绑定 attempt + codec 重启保首帧 IDR）、`d684ec8` JNI 线程清理与 `03d5dd0` 切网恢复；核对 Android FFI 头文件与 `crates/qlink-mobile-ffi/include/qlink_mobile.h` 逐行一致 | `test-android-jni.py` 通过；`qlink-mobile-ffi` 全部 41 项审阅单测 + `--features dev-telemetry` 编译通过；145 `@Test` 静态对齐 | Ubuntu 云构建 JDK 17 JNI 生命周期 C 测 + NDK 27 16KB ELF + 145 JUnit；授权 Android 真机 ADB 采集 `ApplicationExitInfo` / tombstones 真实定性 | **代码已核验 / 待云 NDK 构建与真机 ADB 退出定性** |
| **#8** | **手机和平板 UI 的真实设备验收** | 严格保留现有 UI 样式与 `LiquidGlass.swift` iOS 26+ 原生 `.glassEffect`（未改动）；针对桌面 4 份原素材精准修复：错误提示不再遮挡抽屉开关、宿主更新/引导遮罩时 `hideOverlayChrome` 隐藏鼠键与悬浮球、`IOSBlackConnectingOverlay` 移除 `ViewThatFits` 消除文案空白闪烁、IME 工具条窗口锚点、锁屏面容解锁可达性、收敛 `985152d` `orientForFirstPicture`；修复 `QlinkBridge.swift` 通知观察者泄漏 | `check_apple_wiring.py` 36/36、`apple_candidate_contracts` 等 7 份 Apple 静态合同脚本全过；`apps/desktop` 安全 12/12 + 脚本 26/26 + `npm run build` 通过 | Apple Xcode 26 SDK 云编译；iPhone/iPad（iOS 26+ 液态玻璃）、Android 手机/平板、macOS 真机视觉与触控逐项验收 | **桌面录屏缺陷已按 UI 冻结修复 / 待云构建与四端真机视觉验收** |
| **#9** | **音画同步、画质以及实际显示帧率** | 编译并补测 `391bad8`（Windows 音频跨路由保活、`audio_output.rs`、每对端 playout A/V 时钟）；修复录屏 1 停滞/黑屏期间移动端虚报高 FPS 问题；确认 Windows HUD 不得用解码/接收帧率冒充显示帧率 | `audio_output::tests` 2/2、`audio::tests` 3/3、`wasapi` 5/5、`qlink-media` 188/188 + `quality_recovery` 5/5 + `repair_accounting` 6/6、`apple_media_clock_contracts` 16/16、`apple_audio_ring_contracts` 通过、`hud_never_substitutes_decode_or_receive_for_display_measurement` 1/1 | 移动端真机光学实显帧率、±45ms 物理音画同步与扬声器/麦克风主观听感验收 | **Windows 与统计真相已编译单测通过 / 真机同步与帧率待验** |
| **#10** | **文件与辅助功能的跨平台完整性** | 补齐录屏 1 锁屏前主机在线状态真相（`host_status_truth` 4/4）与截图 4 锁屏面容解锁入口可达性；核验 `scoped_file`、`file_pause`、PTY ticket 与 `mobile_host` 撤销权限联动 | `scoped_file` 11/11、`file_pause` 8/8、`terminal` 3/3、`host_status_truth` 4/4、`service_win` 9/9、`test-concurrent-media.py` 通过 | Win↔Mac↔iOS↔Android 真实跨端文件/暂停续传/PTY/端口/剪贴板/隐私屏/`QlinkHostService` 锁屏面容解锁全量真机验收 | **关键逻辑已补测 / 跨端与锁屏真机验收待执行** |

---

## 三、Gate 1 / Gate 2 深度复查捕获并修复的 4 个实装缺陷

在多代理完成 M1–M4 后，主代理执行冷启动全量本地编译与跨平台审查，实际拦截并清零了 4 个会直接导致 CI 或运行时失败的缺陷（均已提交至 `0e63776` 并完成复测）：

1. **`mobile/ios/QlinkViewer/QlinkBridge.swift`（macOS 云编译阻断）**：`QlinkBridge.swift` 同时编入 `QlinkMac`（无 `UIKit`），原改动无条件引用 `UIApplication.didEnterBackgroundNotification` / `willEnterForegroundNotification` 且泄漏观察者句柄、含死代码分支。已改为 `#if os(iOS)` 保护、保存观察者数组并在 `deinit` 释放、移除死分支。
2. **`crates/qlink-net/src/update_http.rs`（`stalled_stream_times_out_cleanly` 失败）**：流停滞超时只在 `read()` 之前判断并在 `read()` 返回后立即重置计时，导致慢速滴流无法触发超时。已改为在 `read()` 返回后立即检查 `last_progress.elapsed() > stall_timeout`，`update_http::tests::` 恢复 **8/8 全过**。
3. **`apps/desktop/src/App.tsx`（`tsc` TS2448/TS2454 构建失败）**：`useEffect` 在 `const refreshDevices = useCallback(...)` 声明前引用了它。已将声明提前至首次引用之前，`npm run build` 恢复通过。
4. **`apps/desktop/src-tauri/src/lib.rs`（重复符号 `E0428` 与 `clashing_extern_declarations` 警告）**：新增的 `current_user_sid_string` 与行 5757 既有函数重名，且 `GetSecurityDescriptorDacl` 首参 `*const c_void` 与行 3244 `*mut c_void` 不一致。已复用既有 `current_user_sid_string` 并统一签名，`src-tauri` 默认特性与 `--features commercial-authenticode` 均 **0 警告通过，24/24 单测全绿**。

---

## 四、两点式 E 盘本地验证完整证据账本

全部命令均以 `E:\qlink-cache\` 作为唯一缓存根运行于 `E:\Qlink-Integration`（最终验证覆盖 `0e63776`）：

| 验证项 | 覆盖范围与命令 | 实测结果 |
| :--- | :--- | :--- |
| **Rust 工作区全目标编译** | `cargo check --locked --workspace --all-targets` + `qlink-mobile-ffi --features dev-telemetry` + `qlink-hub`/`qlink-host-win`/`qlink-viewer-win` 构建 | **全部通过** |
| **Rust 审阅测试集（与 CI 1:1 对齐）** | `repair-verify-only.yml` 全部 **144 组** 审阅测试（含 `qlink-proto` 24、`qlink-media` 188+5+6+2、`qlink-net` 含 `update_http` 8/8 & `update_trust` 6/6、`qlink-hub` 含 `session_revocation_pop_e2e` 2/2、`qlink-core`、`qlink-tools`、`qlink-mobile-ffi`、`qlink-host-win`、`qlink-viewer-win`、`qlink-win-codec`） | **144/144 组、503/503 用例全部通过** |
| **商业签名可选特性门禁** | `cargo check --locked -p qlink-net -p qlink-host-win --features commercial-authenticode` + `src-tauri --features commercial-authenticode` | **3/3 crate 0 警告通过** |
| **Desktop 前端 & Tauri 原生** | `npm run test:security` (12/12)、`node --test scripts/*.test.mjs` (26/26)、`npm run build` (`tsc && vite build`)、`cargo build` + `cargo test --lib` (含 6 项精确 `red_team_tests::*`) | **12/12 + 26/26 + build + 24/24（0 警告）全部通过** |
| **`deploy/cf-hub` 边缘服务对等测试** | `node --experimental-strip-types --test deploy/cf-hub/test/*.test.mjs`（实跑 `node:sqlite` + WebCrypto Ed25519） | **10/10 全部通过** |
| **CPU 色彩核 AVX2 / 标量双验证** | `python -B scripts/compare-color-cost.py <E-tmp> --verify-only` | **AVX2 8/8 + Scalar 8/8 全部通过** |
| **Apple / Android / 更新根 / 合规守卫** | 13 项 Windows 可执行 Python 守卫（`check_apple_wiring.py` 36/36、`apple_candidate_contracts` 4/4、`mic_generation_contracts` 16/16、`apple_media_clock_contracts` 16/16、`apple_audio_ring_contracts`、`apple_keychain_write_contracts`、`check_update_release_trust` 70 断言+10 文件一致、`check-release-sources`、`test-android-release-signature`、`test-android-jni`、`test-concurrent-media`、`test-qlink-offline-smoke`、`update-root-tool.py self-test`）+ `check_vt_setup.py` 11 项静态接线 + `run-stress-suite.ps1 -ComplianceOnly` | **全部通过；死规则合规 0 违规** |
| **跨平台头文件与 CI 选择器核对** | 3 组 FFI 头文件字节/换行比对；Android 145 `@Test`（65 具名 + 80 冻结）；macOS 18 XCTest（7 Feature + 11 FirstFrame） | **100% 精确匹配** |

---

## 五、独立安全隐私审查与签发边界摘要

详见仓库内两份独立正式文档：
- **独立安全与隐私审查报告**：`docs/SECURITY_PRIVACY_AUDIT.md`
- **发布签名边界与更新信任架构**：`docs/RELEASE_SIGNING_BOUNDARIES.md`

关键事实与诚实披露：
1. **离线 Ed25519 发布根**：公钥 `a31fe0610fffabdd5970c1721163ac68fbaaeac1ddde6485d0c33ddf0fb4fe13` 已编译期固化至 Rust / iOS / macOS / Android 四端；私钥位于 `E:\qlink-cache\offline-keys\qlink-update-root.key`（`git ls-files` 追踪数为 `0`）。
2. **已核验 Android `2.3.2` 发布包指纹**：`E:\Qlink-2.1.0\dist-release\2.3.2\Qlink-Android-2.3.2.apk` 含 APK Signature Scheme v2（1 signer），证书 SHA-256 为 `e933ee99a2953ca7147f5712188667f5e3abfd5a3b0538287ff606648da24b9a`（SHA-1：`0285fb38d1497b1a941774bc59c7541fd4a475d6`）。
3. **无商业 OS 签名证书边界**：当前无 Windows Authenticode（`commercial-authenticode` 特性默认关闭）、无 Windows VDD WHQL、无 Apple Developer ID / Notarization、无 iOS App Store/Enterprise 描述文件，报告中均已诚实披露，未冒称通过操作系统厂商背书。

---

## 六、保守更新后的 24 功能域成熟度与证据评分（严禁虚抬）

对比 Phase 1 基线（**工程 79/120 [66%]、证据 63/120 [53%]**），本次仅按“代码实际闭环 + 本地真实执行通过”保守微调，**绝不提前给出 ≥95 分**——因四端云端原生编译测试与合法授权真机实测尚未执行，证据分严格封顶：

- **当前工程成熟度**：**88 / 120（73 / 100）**（较基线 +9 分；距目标 ≥95/100 仍需真机暴露并修复潜在现场问题及实验优化转正）
- **当前证据成熟度**：**74 / 120（62 / 100）**（较基线 +11 分；距目标 ≥95/100 取决于单次四端云构建 + 合法授权真机矩阵实测闭环）
- **200% 性能提升 & 超越 UU 远程**：**维持 1 / 5（待同条件真机配对 A/B 验证的挑战目标，未计作已达成）**

| 功能域 | 实现（原→现） | 证据（原→现） | 功能域 | 实现（原→现） | 证据（原→现） |
| :--- | :---: | :---: | :--- | :---: | :---: |
| 1. 直连与重连 | 4 → 4 | 3 → 3 | 13. 旋转、缩放和坐标 | 4 → 4 | 2 → 3 |
| 2. 中转与兼容 | 3 → 4 | 3 → 3 | 14. 工具栏、信号、设备卡 | 4 → 4 | 2 → 3 |
| 3. 设备身份与加密 | 3 → 4 | 3 → 4 | 15. 文件传输及数据恢复 | 4 → 4 | 3 → 3 |
| 4. 账户与授权管理 | 3 → 4 | 2 → 4 | 16. 终端功能 | 4 → 4 | 3 → 3 |
| 5. 鼠标键盘触控 | 4 → 4 | 3 → 3 | 17. 端口功能 | 3 → 3 | 3 → 3 |
| 6. 剪贴板手柄快捷键 | 2 → 2 | 2 → 2 | 18. 音频及麦克风 | 4 → 4 | 3 → 3 |
| 7. 屏幕采集与首屏 | 4 → 4 | 3 → 3 | 19. 隐私屏、锁屏、唤醒 | 2 → 3 | 1 → 2 |
| 8. 解码及音画同步 | 4 → 4 | 3 → 3 | 20. 更新与恢复 | 3 → 4 | 3 → 4 |
| 9. 丢包恢复与码率 | 4 → 4 | 3 → 3 | 21. 签名、发布安全 | 3 → 4 | 3 → 4 |
| 10. 实际显示帧率及统计 | 3 → 4 | 3 → 3 | 22. 资源释放、温控、长稳定性 | 4 → 4 | 3 → 3 |
| 11. 文字动态画质 | 3 → 4 | 3 → 4 | 23. Hub 服务 | 3 → 4 | 2 → 4 |
| 12. 多屏与高分辨率高刷 | 3 → 3 | 3 → 3 | 24. 与 UU 及同类产品对照 | 1 → 1 | 1 → 1 |
| **小计（左 12 项）** | **45 / 60** | **38 / 60** | **总计（24 项）** | **88 / 120 (73%)** | **74 / 120 (62%)** |

---

## 七、下一步审批请求（等待您的明确指令）

按照既定治理门禁，当前已冻结在 `E:\Qlink-Integration`（`integration/phase2-0101`），**未经您确认不执行任何远端推送或构建**。请确认是否批准进入下一门禁：

1. **批准动作**：将本冻结候选推送至**专用临时纯验证分支**（例如 `verify/qlink-phase2-0102`），触发 `.github/workflows/repair-verify-only.yml` 的**唯一一次四端纯编译/测试云验证**（涵盖 Windows 审核回归、Ubuntu Android NDK 27 双 ABI 16KB + 145 JUnit、iOS `macos-26-intel` Xcode 26 SDK + Swift 运行时断言、macOS `macos-26-intel` Universal Binary + 18 XCTest `xcresult` 诊断归档）。
2. **严格不做**：不合并 `main`、不打 Tag/Release、不构建正式安装包、不动阿里云/CF 线上服务。
3. **后续安排**：单次四端云验证通过后，再按合法授权硬件矩阵（`ROG` 单台多显卡 PC + iPhone/iPad iOS 26+ + Android + macOS，**不排期 Windows↔Windows 双机测试**）执行真机实测与同条件 A/B 对照。
