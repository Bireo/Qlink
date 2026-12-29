# Qlink 性能验证与回退

## 统计口径

- S0–S1 内部重试和移动端自动重连共用请求 ID，使用单调递增 `event_seq` 与 `is_final` 区分过程上报（含 30 秒后的切网重晋升）和会话终态。传输建立且收到授权确认才计成功，稳定直连在请求发起后 30 秒观测。Hub 拆分独立 `v2_events` 与 `legacy_events` 环形窗口（互不挤压），按序号去重，并以异步后台线程顺序落盘。匿名补报队列全路径持 `.lock` 读写与原子重命名（后台线程落盘，无主线程 `fsync`），每个 Hub 最多 64 条、保留 24 小时，重启后再次连接同一 Hub 时恢复。超过容量或时限、无法持久化或从未再次连接仍可能漏报。
- S2 分开记录重组、解码、提交与显示反馈。Android 首帧以 MediaCodec 渲染回调或匹配时间戳的 TextureView 取帧为准。Windows 使用回绕安全的 `v <= PresentCount` 确认全部待确认视频帧（避免 UI/光标 `Present` 推进计数导致视频帧漏计），画面静止后最多继续查询 200 ms DXGI 统计。iOS 和 macOS 仅确认显示层提交（HUD 显式标出 `sub` 提交耗时并按 `displayFps` 与五段之和自洽展示）。点击回显脚本 `Measure-QlinkInteraction.ps1` 启用 `WGC-FreeThreaded`（带 DXGI/BitBlt 自动回退）+ `timeBeginPeriod(1)` 并输出空载探针抖动 P50/P95 下限（本机实测 P50 0.52 ms / P95 1.05 ms）。缺失的显示数据留空，端到端延迟用同一时钟或高速摄影复核。
- S3–S5 同步采集发送队列年龄、QUIC 积压、在途字节、实际发送带宽、纠错开销、解码耗时和连续缺帧。将文字滚动、静态小字、视频和窗口拖动分别回放，保持分辨率、目标帧率和编码器一致。

## 实验开关

默认关闭。启动对应进程前将单项环境变量设为 1，重启并新建会话。回退时移除变量并重启。先逐项与默认组对照，再验证组合。开关仅控制对应实验，基础修复随构建生效。

| 变量 | 作用 |
| --- | --- |
| QLINK_ADAPTIVE_CWND | QUIC 拥塞窗口下限自适应 |
| QLINK_SMOOTH_WAN | 发送端广域网平滑发包 |
| QLINK_OUTPUT_DEADLINE | 接收端按剩余输出时间限制预测帧重传 |
| QLINK_STRICT_WIRE_BUDGET | Windows 自动模式按非局域网 QUIC 发送量与双队列变化预留最多 20% 额外开销 |
| QLINK_FRAME_AGE | Windows 自动模式在非局域网积压时，将预测帧发送前的等待上限从 180 ms 缩短至最低 90 ms，保留关键帧与低帧率保护 |
| QLINK_NORMALIZE_CONTENT | Windows 按像素、帧率和编码格式校正内容判断，持续运动 80 ms 后切换，保留 250 ms 退出缓冲 |
| QLINK_STABLE_UPSCALE | 延长升档前的稳定观察期 |

## 本地复测

在仓库根目录运行以下命令。媒体测试仅优化该包，保留音频 CPU 验收阈值。

```powershell
cargo test --offline -p qlink-core -p qlink-net -p qlink-mobile-ffi --lib -- --test-threads=1
cargo test --offline -p qlink-media --lib --config "profile.test.package.qlink-media.opt-level=2" -- --test-threads=1
cargo test --offline -p qlink-hub --lib telemetry_
$env:QLINK_EVIDENCE_DIR = Join-Path $env:TEMP ("qlink-evidence-" + [guid]::NewGuid())
cargo test --offline -p qlink-core --test stress_net_media_weak_suite stress_weak -- --test-threads=1
cargo test --offline -p qlink-core --test e2e_session e2e_ -- --test-threads=1
```

本轮 WEAK-01 固定种子模拟结果如下。每组 250 帧，包含依赖帧被丢弃的情况。时间来自模拟帧间隔，不能推算真实屏幕卡顿或直连成功率。开启前三个开关后恢复帧数与默认组相同，模拟无法证明各实验路径都已触发。

| 丢包 / 乱序 | 完整恢复帧 | 最长连续缺帧 ms | 结束时仍缺帧 ms |
| --- | ---: | ---: | ---: |
| 5% / 10% | 219 | 368 | 0 |
| 10% / 15% | 194 | 320 | 0 |
| 20% / 25% | 107 | 336 | 0 |
| 30% / 25% | 23 | 768 | 352 |

## S4–S6 闭环验证

接收端保留断链请求，控制队列满时重试，只有入队的关键帧或显式 LTR 恢复帧能结束等待。Windows 发送端按会话统计视频原始字节和分片后字节，排除其他观看者及被拒绝的帧。严格预算实验使用实际分片开销和目标冗余的较高值。统计不包含 QUIC 头与重传。中转路径上出现排队时，发送端根据目标帧间隔限制过快的预测帧，单次计划等待最多 16 ms。

弱网回归命令如下。沿用上面的证据目录变量，结果写入 WEAK-FEEDBACK/result.json。

```powershell
cargo test --offline -p qlink-core --test stress_net_media_weak_suite stress_weak_feedback_recovery
cargo test --offline -p qlink-core --test e2e_session -- --test-threads=1
```

每组 500 帧，帧间隔 16 ms，反馈往返 80 ms，每 100 帧强制连续丢掉 3 帧。对照组每 25 帧发送关键帧，固定纠错比例为 18%。反馈组增加按需关键帧和动态纠错下限。两组按帧号和分片序号使用相同随机序列。表中箭头从对照组指向反馈组。

| 额外随机丢包 | 恢复帧数 | 最长缺帧 ms | 分片字节增幅 |
| --- | ---: | ---: | ---: |
| 0% | 420 → 450 | 256 → 160 | 2.0% |
| 5% | 420 → 450 | 256 → 160 | 2.0% |
| 10% | 270 → 396 | 2400 → 400 | 3.2% |
| 20% | 74 → 221 | 2720 → 720 | 11.8% |
| 30% | 10 → 59 | 7088 → 720 | 21.3% |

这是固定分片损失下的机制对照，未模拟带宽瓶颈、硬件编码耗时、系统显示或真实运营商 NAT。对照组不代表旧版软件。30% 额外丢包时仍有 441 帧未恢复，不满足流畅远控需求。该场景需要继续验证降低源帧率和分辨率后的净收益。

## 持续丢帧与受限带宽回放

Windows 自动画质在非局域网收到连续两个约 500 ms 的损伤窗口后降低源负载。严重丢包或积压时，活跃流连续至少 300 ms 确认 6 帧损伤可提前进入紧急档，损伤间隔超过 200 ms 重新计时。普通降档上限为 720p、24 fps、1500 kbps，紧急档为 480p、20 fps、500 kbps。保留用户手动指定的画质和显式超分辨率设置。紧急档只在队列已排空或排队很短时提高纠错，超大关键帧保留低码率保护。每连续 8 个健康活动窗口恢复一档。共享同一编码流时，旁观端不能改动控制端的温度限帧和网络状态。

以下命令复现 10 秒、1.8 Mbps、100 ms 队列上限的固定种子回放。两个组都运行分片、纠错解码和按需关键帧请求。对照组模拟固定 2400 kbps、50 fps、35% 冗余，实验组使用源负载控制器。发出的总帧数不同，按相同时间比较。模拟未运行真实硬件编码器或完整传输栈，结果不能推算旧版本或公网真机表现。

```powershell
cargo test --offline -p qlink-media --lib --config "profile.test.package.qlink-media.opt-level=2" weak_link:: -- --nocapture
```

| 随机丢包 | 恢复帧 / 发出帧 | 最长缺帧 ms | 发送分片字节 |
| --- | --- | --- | --- |
| 20% | 1/500 → 147/229 | 9860 → 1000 | 5736132 → 1726770 |
| 30% | 1/500 → 105/229 | 9855 → 1005 | 5736132 → 1823430 |

前一轮 15 fps 紧急档两组分别恢复 104/197、67/197 帧，最长缺帧均为 1610 ms。当前两组超过 100 ms 的缺帧段分别为 11、19 次，扣除每段前 100 ms 后累计为 2300、4265 ms。固定高负载对照每组仅出现 2 次长停顿，画面几乎一直冻结。当前结果尚未达到停顿次数减半目标。真机验收需验证重配时长、文字可读性与恢复过程。诊断中的 quic_tx_kbps 包含本连接 QUIC 负载、重传和其他流量，未计外层 IP、隧道和独立连接。non_video_and_transport_kbps 使用发送量与队列变化估算，样本缺失时留空，不能直接当成精确的协议开销。

## Stage 0–4 全量对抗审计修复与本地回归记录（本地已验证，未替代真机）

- **Stage 0–4 + 四域对抗审计修复后 Rust 工作区与桌面构建**（`e:\Qlink-2.1.0`，离线模式）：
  - `qlink-proto --lib`：**21/21 通过**（含 `exp_flags` 7 开关原子计数、`HostStatus.supports_relay_rollback` 向下兼容协商）；
  - `qlink-net --lib`：**114/114 通过**（含 `diag` 锁外异步写盘、`mux::rebind_sockets_for_handover` 清理旧 `relay_qad_addr` 与 `clear_known_direct`、自适应 CWND 触发验证）；
  - `qlink-media --lib`（`opt-level=2`）：**145/145 通过**（含 `fec` 75% 紧急恢复帧 RS+RLNC FEC、NaN 防护、`FLAG_INTRA_REFRESH` 连续性校验与精确 `dependency_drops` 计数、350ms 关键帧 NACK、`sqc` 平队列保紧急 FEC、`pacer` 修复 60fps `QLINK_SMOOTH_WAN` 截断、`operating_point` 默认解锁 `Auto+OfficeText` 自动保清、`weak_link` 6 种子真实 15–35 KB IDR 回放）；
  - `qlink-core --lib`：**29/29 通过**（含 `attempt` 锁外投递、`host` `supports_relay_rollback` 透传/`epoch_rtt_baseline` 重置/确认门控清理中转、`viewer` `watch` 零丢唤醒 + `ws_pump` 唤醒 + `HostCandidateBook` `revision` 修订 + `<=v2.2.9` 回滚兼容门控 + 精确 `output_deadline` 触发）；
  - `qlink-core --test e2e_session`：**11/11 通过**（1 ignored）；`qlink-core --test stress_net_media_weak_suite`（`opt-level=2`）：**6/6 通过**（证据写入临时目录，未污染仓库 `results/`）；
  - `qlink-hub --lib`：**24/24 通过**（含 `v2_events`/`legacy_events` 分环隔离与异步后台写盘）；
  - `qlink-viewer-win`：**19/19 通过**（0 错误 0 警告，含 DXGI `<=` 回绕确认、HUD `total_p50_ms` + `displayed_fps`、Control Hub 滚动与视口裁切点击、不可用 VDD 门禁、中转辅助双向 `assist:on/off` 热切、`cli_intent` 接线、WASAPI 拔插耳机自动重连）；
  - `qlink-host-win`（`opt-level=2`）：**57/57 通过**（0 错误 0 警告，含 `service_win` `%ProgramData%\Qlink` DACL 保护与 `FILE_FLAG_FIRST_PIPE_INSTANCE` + Overlapped 2s 超时防 Slowloris、安全 `LOAD_LIBRARY_SEARCH_SYSTEM32`、RAII `DesktopRestoreGuard` 与 `WTS_SESSIONSTATE_LOCK` 防 UAC 误输密码、`capture_registry` `sub_id` 防竞态退订与满 4 观看者升迁、RAII `LowTierOwnerGuard`、`PointerOnly`/`Timeout` 250ms 退出迟滞、3 项 Host 真实环境变量开关探针）；
  - `qlink-win-codec --lib`：**55/55 通过**（2 ignored，含本机 RTX GPU `nvenc_live_roi_qp_delta_map_h264_and_hevc_smoke` 与 `vram_ring::c4_snapshot_latest_survives_high_consume_and_reports_empty_and_shutdown`）；
  - `qlink-mobile-ffi`：`cargo check` 通过，`autotest_stage_summary_computes_percentiles_and_pass_verdict`（`--features dev-telemetry`）通过；三份 `qlink_mobile.h` 逐字节一致（SHA-256 `a0c4046b...`）；
  - `apps/desktop/src-tauri --lib`：**17/17 通过**（含 `host_spawn_lock` 消除双开、`rollback-slot` `%LOCALAPPDATA%` 路径/签名校验与环境变量传参防 PowerShell 注入、`%ProgramData%\Qlink\host-service-env.json` 提权写入、`open_windows_mic_privacy_settings` STA 线程）；
  - `apps/installer/setup-ui --lib`：**3/3 通过**（0 错误 0 警告，含 `bin\` DACL 加固与 `quote_win_arg` 尾反斜杠转义）；`npm --prefix apps/desktop run build` 通过；`node apps/desktop/scripts/red-team-security.test.mjs`：**12/12 通过**。
- **Stage 2 极端弱网 6 种子 × 15–35 KB 真实 IDR 回放（10 秒 @ 1.8 Mbps，预算 2.25 MB）**：
  - 20% 随机丢包（seeds 11, 29, 47, 73, 101, 157）：最长缺帧 **2480 ms → 870 ms**（均值 `2150 → 612 ms`），平均恢复帧 `43 → 111`，最高字节 `1,792,052 / 2,250,000`；
  - 30% 随机丢包（seeds 11, 29, 47, 73, 101, 157）：最长缺帧 **8800 ms → 885 ms**（均值 `5820 → 706 ms`），平均恢复帧 `9 → 68`，最高字节 `1,818,750 / 2,250,000`。
- **Stage 4 七项实验开关双向强门禁矩阵（`./scripts/Test-QlinkPerformance.ps1`）**：
  - 全部 9 组试验通过（`default`、`7` 项单开、`combined`），同时强制校验「开启开关触发 `> 0` 且禁用开关触发 `== 0`」：`default=0`、`QLINK_ADAPTIVE_CWND=3`、`QLINK_SMOOTH_WAN=1`、`QLINK_OUTPUT_DEADLINE=2`、`QLINK_STRICT_WIRE_BUDGET=1`、`QLINK_FRAME_AGE=1`、`QLINK_NORMALIZE_CONTENT=2`、`QLINK_STABLE_UPSCALE=1`（`combined` 合计 11 次精确触发）。
- **点击回显探针自检（`./scripts/Measure-QlinkInteraction.ps1 -SelfTest`）**：通过，`WGC-FreeThreaded + timeBeginPeriod(1)` 空载采样下限 **P50=0.52 ms / P95=1.05 ms**，补齐 `RoUninitialize()` / 幂等 `Dispose()` / 空数组 `$null`（无 `NaN` JSON）与纯白 `#FFFFFF` 掩码校验。
- **代码卫生与合规检查**：`git diff --check` 0 报错；`.gitignore` 已忽略 `apps/installer/target/`；`results/` 0 污染；三端 `AppUpdater` 零 `typeflow.l.cd` 活跃下载源；四端零明文解锁密码持久化。
- **本机服务现网核查（只读，未改动已安装目录）**：当前本机已安装的旧版 `D:\Tool\Qlink\bin\qlink-host-win.exe` 对应的 `QlinkHostService` 为 `STOPPED (1077)`、`START_TYPE=DEMAND_START`、无 `--hub-url` 参数；系统注册表 `SoftwareSASGeneration` 已为 `0x3`。待新构建安装或管理员态实跑后进行真机锁屏自动解锁实测。
- **待 Stage 5 跨平台编译与真机验收项**：
  - **Android**（本机无全局 Gradle / Android SDK 35）：需在 Android 构建环境运行 `:app:testProdDebugUnitTest :app:compileDevDebugKotlin`（含 3 个新增/扩展测试文件共 **37 项** `@Test`：`TouchGesturePolicyTest` 21、`SecureCredentialStoreTest` 10、`AndroidPermissionControllerTest` 6）并真机复验二次启动解锁密码保留、FGS、三指长按右键/三指轻点虚拟鼠标、HUD 静止态与 Tab 1/2 外接键盘；
  - **iOS / iPadOS & macOS**（本机无 macOS / Xcode 26）：需在 macOS + Xcode 26 Runner 重编 `QlinkCore.xcframework` / `libqlink_mobile_ffi.a`（当前本地静态库缺失 3 个新 C 符号）、编译 `Qlink` / `QlinkDev` / `QlinkMac`、运行 `QlinkMacFeatureTests`，并真机复验橙色麦点（含切后台即刻停麦）、TN3179 本地网络弹窗、Keychain 迁移、消除双重 Safe Area、键盘底边距防跳动、悬浮鼠键/滚轮布局、三指手势、HEVC 看门狗、macOS 远端音频播放与原生 `.glassEffect`；
  - **实网 A/B 与长稳**：7 项实验开关与 `QLINK_NVENC_ROI` 仍保持默认关闭，待双机真机实测达标后再评估转正。

## S6 真机验收待执行

1. 在相同设备与时段交替运行基线和候选版本，覆盖 Android、iPhone、iPad、Windows 和 macOS，分别记录运营商、网络类型和中转策略。测试 Wi-Fi 切蜂窝、切回、短断网、后台恢复和 PC 长会话。
2. 每组记录尝试数、稳定直连数、失败原因、首次出画及恢复时间 P50/P95、每分钟超过 100 ms 的停顿、实际显示帧率和带宽。核对日志确认相应实验路径被执行。
3. 检查切网后旧路径未抢回会话，强制中转策略有效。若出现会话挂死、越过用户连接策略或输入卡住，停止该组试验。若直连、延迟、连续缺帧或文字清晰度退化，关闭对应开关并复测。基础修复回退使用原有构建。
4. 在真机检查长按拖选、双击、缩放后抬指、横屏侧栏、悬浮球和手写。剪贴板覆盖拒绝授权、空文本、中文、换行和 emoji，核对远端无重复输入。
