# Qlink 性能开发交接

## 接手前

基线为 v2.2.9（a54d7c4），改动在当前工作区，包含未跟踪的 Rust 模块、移动端测试和文档。请直接打开这一工作区，单独检出基线会丢失这些进展。先读根目录 AGENTS.md、docs/PERFORMANCE_VALIDATION.md、docs/MOBILE_INPUT_REGRESSION.md 和本页，再用 git status --short 核对。保留用户改动，排除 apps/installer/target 等产物，无需发版、部署或改变下载源。

原设计稿 Qlink-Performance-Plan.md 的第 9、10 节给出验证矩阵和退出条件。使用下面的验收标准即可独立继续。阶段完成要同时记录代码、自动化、真机三种证据。没有实测数据时留空。

## 本轮实际进展与下一步

### 分阶段总路线（Stage 0 → Stage 5）

| 阶段 | 范围与核心交付 | 当前状态（严格区分开发 / 本地单测 / 真机） |
| --- | --- | --- |
| **Stage 0** | 观测底座止血（DXGI `<=` 回绕安全确认、`WGC-FreeThreaded + DXGI/BitBlt + timeBeginPeriod(1)` 高精度回显脚本、`Attempt` 单调序号与 30s 后重晋升、Hub `v2_ring/legacy_ring` 分环与异步写盘、`diag.rs` 持锁读写与去主线程 `fsync`、Host 顶层 `path_epoch` 过滤/`live_route`/解码上限硬封顶/长拖拽保终点）+ Windows `QlinkHostService` 生命周期与安全桌面自动解锁彻底修复（含两轮安全审计修复：`export_diag` 管道改为内联 JSON 消除 SYSTEM 任意路径写入、消除双开 Host 竞态、升级保留服务参数、单次 UAC、Tauri 异步命令）+ 桌面端服务与回滚设置卡片 | **已开发 + 审计修复完成 + Windows 本地单测/编译通过**（待管理员实机安装/重启服务后锁屏真机验收） |
| **Stage 1** | 全端系统权限体系（Android `MulticastLock`/运行态权限状态机/按需 FGS 多源追踪与 Android 12+ 契约/备份排除/清理僵尸 `READ_MEDIA_*`/设置权限页；iOS TN3179 本地网络探测与 `deinit` 修复/`NSBonjourServices`/相机被拒深链/原生 `PasteButton`/设置权限页；macOS 停启动乱弹 TCC 窗/补输入监控与本地网络/Viewer 麦克风回调/Keychain `kSecReturnAttributes` 存在性查询/Hardened Runtime Entitlements；Windows 服务/SAS/防火墙/WASAPI STA 权限页）+ iOS 锁屏橙色麦克风点修复 + iOS Keychain / Android Keystore AES-GCM 解锁密码迁移与掩码 + 清理三端废弃更新域名 `typeflow.l.cd` | **已开发 + 静态审计修复完成**；Windows 端编译与单测通过；Android / iOS / macOS 改动已完成跨目标静态语法、签名与清单校验，**待对应平台 SDK（Gradle Android SDK 35 / macOS Xcode 26）编译及真机验收** |
| **Stage 2** | P1.2 双端带代次切网与显式回滚闭环（解除 `bg_promoter` 4s 退出、双向带 `generation` `CandidateUpdate` + 清旧 `known_direct`、修 `acked` 与静态桌面保活探测、显式 Relay `SwitchPath` 回滚消除半双工黑洞）+ P1.1 极端弱网破 1000ms 冻结（消除 `>13KB` 12% FEC 断崖、紧急恢复帧高 FEC 至 75% 与 350ms 关键帧 NACK、修中转 `min_rtt` 污点、接收消费 `FLAG_INTRA_REFRESH` 渐进自愈与超时回退 IDR） | **已开发 + 本地单测/多轮模拟/E2E 集成通过**（6 种子 15–35KB 真实 IDR 弱网回放最长缺帧 20% 丢包 `2480→870ms`、30% 丢包 `8800→885ms`；**待跨运营商真机 10 轮切网实测**） |
| **Stage 3** | 全端 UI / HUD / 交互打磨：iOS 消除双重 Safe Area、重构竖/横屏悬浮鼠键与 ≥44pt 滚轮不遮画面、补回 1.2s HEVC 静默黑屏看门狗与暗黑模式；Android HUD 真实渲染帧率与静止桌面防误报、Tab 1/2 外接键盘、悬浮球防瞬移、挖孔避让、≥48dp 滚轮热区；Windows Viewer HUD `total_p50_ms` + DXGI `displayed_fps`、Control Hub 滚动、不可用 VDD 置灰、中转辅助 0ms 热切；macOS 真实 `displayFps` 纠偏 `@ 60Hz`、移除空壳 VSync、多屏 ProMotion/`backingScaleFactor` 动态监听、非连续显示器 ID、全量分辨率、中转辅助 0ms 热切与 macOS 26 原生 `.glassEffect`；移动端直触模式落地确认交互：**三指按住一段时间 = 右键，三指轻点 = 唤出虚拟鼠标，优化触发时间与位移容差防误触，抽屉保留单指长按行为切换（默认左键拖动）** | **已开发 + Windows 本地单测通过（18/18）+ Android/iOS/macOS 静态校验与单测编写完成**（**待 Xcode 26 / Android SDK 35 编译与真机 UI/手势验收**） |
| **Stage 4** | P1.3 七项实验开关原子触发计数（`qlink-proto::exp_flags`）接入会话摘要 JSON 与 `Test-QlinkPerformance.ps1` `triggers > 0` 强门禁（顺修 `pacer.rs` 60fps `QLINK_SMOOTH_WAN` 被 6ms 截断空转的旧 Bug）+ P2.1 `Auto + OfficeText` 自动文字保清、接线 `cli_intent`、修复 `PointerOnly`/`Timeout` 绕过 250ms 退出迟滞、DXGI `GetFrameDirtyRects` → `VramInputRing` → 默认关闭的 `QLINK_NVENC_ROI=1` NVENC-only `qpDeltaMap` ROI 实验 + P2.3 多观看者 High/Low 闭环（共享 High 独立 CC/FEC、`LowTierOwnerRegistry` 顺位接管、控权移交 `Low → High` 升迁、Low 动态分辨率与 `38–46` `max_qp`） | **已开发 + 本地全量单测、7 开关全触发矩阵（9/9）与本机 RTX NVENC ROI 实机编码烟测通过**（**待双机配对真机 A/B 对照决定哪些实验开关转正为默认开启**） |
| **Stage 5** | 重编 `QlinkCore.xcframework`、全平台云端/本地构建、跨运营商 4G/5G/Wi-Fi 与 30 分钟长稳真机验收 | 待用户确认后进入 Stage 5 |

### 既有 P1/P2 模块明细

| 工作 | 本地已完成 | 接手后优先处理 |
| --- | --- | --- |
| Stage 0 / 解锁与服务 | `service_win.rs` 改用 `TokenUser + EqualSid` 修复 `is_running_as_system()`，补全 `SoftwareSASGeneration` 与防火墙放行规则、受保护 `host-service-env.json` 及 `\\.\pipe\QlinkHostControl`；`system_ops.rs` 独立干净线程先降级附着 Winlogon、无 `VK_SPACE` 污染、发送后 2.4s 闭环校验解锁结果；桌面端自动接管已安装的 `STOPPED` 服务并接入设置页「Windows 系统服务与权限」与回滚按钮；Viewer 补齐 `unlock_failed:` 与 WASAPI 权限拒绝提示 | 本机实测仍运行旧版安装包 `D:\Tool\Qlink\bin\qlink-host-win.exe`（`STOPPED / 1077`）；待用户允许打包/更新或管理员实跑新构建后，真机验证 `RUNNING` + `SYSTEM` + 锁屏 PIN/密码自动解锁 |
| Stage 1 / 权限与隐私安全 | iOS 跨会话强制清零 `micActive` 与 `deactivateAudioSessionAfterMicStop` 修复锁屏橙色麦点、TN3179 本地网络探测、Keychain 密码迁移、`PasteButton`、权限中心；Android `LanMulticastLock`、`AndroidPermissionController`、`QlinkKeepAliveService`、`SecureCredentialStore`（Keystore AES-GCM）、密码掩码与去 `READ_MEDIA_*`；macOS 移除启动期 `SCShareableContent` 与目录扫描防连弹 TCC、补输入监控/本地网络/Viewer 麦克风回调/自动解锁闭环与 Entitlements；三端 `AppUpdater` 移除 `typeflow.l.cd` | 在 macOS Xcode 26 与 Android SDK 35 环境编译运行 `QlinkMacFeatureTests`、`SecureCredentialStoreTest`、`AndroidPermissionControllerTest` 并真机复验 |
| P1.1 | 消除 `>13KB` 12% FEC 断崖（紧急恢复帧动态给到 50%–75% FEC，`sqc.rs` 平队列高丢包不压回 16%）、开启 350ms 高 RTT 关键帧专用 NACK、修复中转节流 `min_rtt` 污点（改用 `path_epoch` 重置滑动基线 RTT）、接收端消费 `FLAG_INTRA_REFRESH` 渐进自愈与超时回退 IDR。6 种子 15–35 KB 真实 IDR @ 1.8 Mbps 回放：20% 丢包最长缺帧 `2480→870 ms`（均值 `612 ms`），30% 丢包 `8800→885 ms`（均值 `706 ms`），均低于 2.25 MB 预算 | Stage 5：公网真机弱网（限速/丢包路由器 + 4G/5G）实测停顿次数、恢复画质与断线率 |
| P1.2 | 解除 `bg_promoter` 4 秒退出（无候选时休眠等待 `ready_rx`/`cand_notify`）、实现双端带单调 `generation` 的 `CandidateUpdate` 与 `HostCandidateBook` 公网/LAN 分层、切网清理 `ctrl_seen_viewer_direct` 与 `mux.clear_known_direct()`、修正 `SwitchPathAck` 确认括号并增加静态桌面轻探针保活、确认超时与主动桥接时显式向 Host 发送 `route_kind >= 3` Relay 回滚，10 轮模拟切网与 E2E 全绿 | Stage 5：两家运营商 Wi-Fi↔蜂窝各 10 轮真机复验，确认 3/10/30 秒直连率与零半双工黑洞 |
| P1.3 | 在 `qlink-proto::exp_flags` 建立 7 项实验开关轻量原子触发计数器，仅在实际改变行为的分支递增，接入 `qlink-mobile-ffi` 与 `qlink-host-win` 会话摘要 JSON；修复 `pacer.rs` 60fps `QLINK_SMOOTH_WAN` 被 6ms 截断的空转 Bug；`Test-QlinkPerformance.ps1` 全部 9 组试验通过且强门禁同时校验「开启开关触发 `> 0` 且禁用开关触发 `== 0`」（`default=0`，`combined=11`） | Stage 5：双机配对逐项单开跑真机 LAN 回显（P95 增幅 ≤ 2ms）与首帧（≤ +5%）红线后，决定哪些开关转正默认开启 |
| P1.4 | Windows 输入积压合并悬停、长拖拽满 256 槽原地覆写尾部 `MouseAbs` 保终点坐标，预留 32 释放位；`Measure-QlinkInteraction.ps1` 升级为 `WGC-FreeThreaded`（带 DXGI/BitBlt 自动回退）+ `timeBeginPeriod(1)` + 修复纯白 `#FFFFFF` 掩码冲突与 `RoUninitialize`/空数组 `$null`，本机 `-SelfTest` 空载探针地板降至 **P50=0.52 ms / P95=1.05 ms** | Stage 5：真机实测按下到屏幕变色 P50/P95，验证高负载与并发文件传输下延迟与零丢输入 |
| P2 | 解除 `Auto + OfficeText` 需显式意图的限制（自动 30 fps 保分辨率 + 紧缩静态文字 `max_qp`）、接线 `qlink-viewer-win` `cli_intent`、修复 `PointerOnly`/`Timeout` 绕过 250ms 退出迟滞；打通 DXGI `GetFrameDirtyRects` → `VramInputRing` → 默认关闭的 `QLINK_NVENC_ROI=1` NVENC-only `qpDeltaMap` ROI 实验（本机 RTX H.264 16×16 & HEVC 32×32 烟测通过）；闭合多观看者 High/Low（共享 High 独立 CC/FEC、`LowTierOwnerRegistry` 顺位接管、控权移交 `Low→High` 升迁、Low 动态分辨率与 `38–46` `max_qp`） | Stage 5：多端真机回放中文小字 OCR / 30 分钟温控功耗 / 双端多观看者接入退出与控权移交实测 |

**当前下一步**为进入 **Stage 5**（在用户明确指令后执行：macOS 重编 `QlinkCore.xcframework` + Xcode 26 构建 iOS/macOS、Android SDK 35 编译与单测、Windows 管理员态服务与锁屏解锁真机实测、跨运营商 4G/5G/Wi-Fi 与多端体验验收）。没有真机实测数据前，严格区分「已开发 / 本地单测通过 / 真机通过」。

## 本地复测

在仓库根目录使用 PowerShell 7。矩阵只在当前进程临时设置变量，退出时恢复。每组结果写到命令打印的临时路径，matrix.json 列出用例选择和通过数量。不同组会重复执行相同用例。

```powershell
./scripts/Test-QlinkPerformance.ps1
./scripts/Measure-QlinkInteraction.ps1 -SelfTest
$env:QLINK_EVIDENCE_DIR = Join-Path $env:TEMP ("qlink-check-" + [guid]::NewGuid())
cargo test --offline -p qlink-core --lib -- --test-threads=1
cargo test --offline -p qlink-core --test stress_net_media_weak_suite stress_weak -- --test-threads=1
cargo test --offline -p qlink-media --lib --config "profile.test.package.qlink-media.opt-level=2" -- --test-threads=1
cargo test --offline -p qlink-host-win --bin qlink-host-win capture_registry::tests -- --test-threads=1
cargo test --offline -p qlink-host-win --bin qlink-host-win interaction_backlog
cargo check --offline -p qlink-host-win -p qlink-viewer-win -p qlink-mobile-ffi -p qlink-hub
git diff --check
```

### 点击回显实测

1. 在被控电脑浏览器中全屏打开 scripts/interaction-target.html。将控制端 Qlink 放在 Windows 主屏并全屏，确认中央色块可见，无悬浮窗遮挡。
2. 在控制端运行 `./scripts/Measure-QlinkInteraction.ps1 -Samples 30`，5 秒内切回 Qlink。将指针留在色块下方，逐次左键点击，等待变色后再点下一次。将远端收到次数和有效样本数对账。首次超时即停止，避免后续点击错配。
3. 测量从本机检测到左键按下到桌面中心像素变色的时间。只采样一个像素，输出耗时与超时数，不记录屏幕图像。结果包含轮询误差，系统合成与硬件扫描输出之间仍有差异。HDR、覆盖层或 GDI 无法读取的显示路径用高速摄影复核。自检只验证脚本编译和分位数计算。

## P0 已有基础

- crates/qlink-core/src/attempt.rs、qlink-net/src/diag.rs、qlink-hub/src/lib.rs 和移动 FFI 已处理重连共用 ID、授权后成功、离线补报与去重。重启后的补报依赖再次连接同一 Hub。
- Android 以 MediaCodec 回调或匹配 PTS 的 TextureView 取帧确认首帧。Windows 延迟查询 DXGI。Apple 只能确认显示层提交。此前 Android JVM 用例 30 项通过，测试副本跳过原生构建。Apple 仅做过语法检查。
- crates/qlink-media/src/weak_link.rs 与 Windows 被控端已有自动降档。曾在 1.8 Mbps、100 ms 队列的 10 秒模拟里记录到 1.61 秒最长缺帧，仍需要改善。不要把不同负载的 WEAK-01、WEAK-FEEDBACK 和受限队列回放合成一个提升百分比。

## P1 按顺序验收

| 优先级 | 工作与文件 | 必测项和通过条件 |
| --- | --- | --- |
| P1.1 弱网 | weak_link.rs、feedback.rs、governor.rs、qlink-core/src/host.rs。缩短持续严重损伤的识别时间，保留单次突发保护。核对关键帧大小、纠错比例、发送队列和恢复冷却 | 同时跑无损、随机丢包、突发丢包、带宽下降及恢复。等时长对照报告有效帧数、最长及累计缺帧、请求次数、字节数。禁止靠更大流量、无限关键帧或破坏参考链换结果 |
| P1.2 直连 | qlink-core/src/viewer.rs、host.rs、qlink-net/src/mux.rs。检查候选晚到、旧代次、休眠恢复、切网与回退 | 两家运营商，Wi-Fi→蜂窝→Wi-Fi 各 10 轮。分别测正常直连、仅辅助、强制中转。记录授权后的 3/10/30 秒稳定直连、首帧和恢复 P50/P95。旧代次不得抢回连接，辅助不得越权，保留现行费用及带宽限制 |
| P1.3 实验开关 | 见 PERFORMANCE_VALIDATION.md 的七个变量。每次只改一项并重启双方，按默认、单项、组合顺序对照 | 收集触发次数、队列驻留、在途量、重传和实际发送量。未触发记为未覆盖。稳定 LAN 回显 P95 增幅不超过 2 ms，首帧 P95 增幅不超过 5%，未获真机证据时保持默认关闭 |
| P1.4 交互 | 先测按下到远端画面真实回显，再分解为输入、采集、编码、排队、解码、显示。用单一时钟，禁用本地指针动画作为测试信号 | 固定刷新率和分辨率，LAN、蜂窝、强制中转及并发文件传输分别对照。记录样本量、P50/P95、超时和误触。目标为 P95 下降 20%，输入不丢失、不乱序。用高速摄影复核 |

主目标为弱网动态内容下每分钟超过 100 ms 的停顿次数下降 50%。同时要求总停顿、最长停顿和断线率不升。基线为零报告绝对值。发生花屏、假首帧、错误输入或掉线时停止扩大试验，撤回最后一项改动后重测。

## P2 在 P1 本地回归通过后推进

1. **小字与区域画质**。先在归一化内容判断下回放中文小字、暗色终端、滚动和视频。静止后 150/300/600 ms 采样，对比同线速 OCR 错误。再按编码器能力试验区域量化，限制覆盖率、QP 偏移和总比特。无能力则保留全帧路径。目标为文字错误率下降 20%，运动素材 VMAF 提高 3 分。
2. **温控与功耗**。按设备温度即时收紧、持续降温后逐级恢复，不覆盖手动设置。测 30 分钟持续运动、后台恢复、充电与电池供电，记录温度、显示帧率、音画偏移和每有效显示帧耗能。目标为等质量能耗降低 15%。
3. **多观看者**。检查 capture_registry.rs 的 High/Low 分配与共享控制权。先接快端，再接慢端，逆序退出并测试控制权切换。慢端不可改变快端共享编码设置。比较首端帧率、显存、编码实例和各自发送预算，保持现有实例上限。
4. **长稳与兼容**。新旧端混连、不同编码器、HEVC 回退、热插拔、锁屏唤醒、断网、剪贴板和输入中断按平台复测。至少一次长会话记录 CPU、内存、显存、断连与恢复。出现回归则按相反顺序撤回实验开关。基础代码改动使用单独的基线构建对照，勿覆盖当前工作区。

## 验证记录格式

每次保存提交及本地改动标识、设备系统、编码器、分辨率、刷新率、网络组、开关、随机种子、试验时长、成功数/总数和原始结果路径。不要记录设备码、IP、凭据、屏幕内容或按键。用临时目录保存回归结果，避免覆盖仓库 results 历史证据。
