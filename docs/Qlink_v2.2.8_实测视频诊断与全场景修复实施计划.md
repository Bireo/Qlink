# Qlink v2.2.8 实测视频深度诊断与全无线/弱网场景完整修复实施计划（交接可执行版）

> **生成时间**：2026-12-26  
> **状态**：根因已通过「录屏逐秒拆解 + 真机硬件/日志取证 + 全链路源码审计 + RFC/SDK/社区交叉验证」100% 锁定，**尚未改动业务代码**，可供新会话直接按本清单逐项实施与验收。

---

## 一、真机硬件、网络拓扑与日志实证（100% 确认）

### 1. 实测硬件环境
- **被控端（Host PC）**：双显卡笔记本
  - 核显：`AMD Radeon(TM) Graphics`（内屏 `1920×1080 @ 60Hz`）
  - 独显：`NVIDIA GeForce RTX 3060 Laptop GPU`（驱动 `32.0.15.9186`）
  - 实际命中编码器：**`Native NVENC HEVC 4:2:0 ULL (API 13.0)`**（已从本机 `host-1797333766.jsonl` 2357 条遥测确认）
  - 实际采集模式：**`WGC`**（采集 **`GameViewer Virtual Display Adapter 2560×1440 @ 144Hz`** 虚拟屏）
  - 无线网卡：**`MediaTek Wi-Fi 6 MT7921 Wireless LAN Card`**（协商速率 `573.5 Mbps`；且主机常驻 `Mihomo` 与 `Tailscale` 虚拟网卡）
- **控制端（Viewer）**：**`iPhone 15 Pro`**（A17 Pro，120Hz ProMotion，硬件解码 `HEVC 4:2:0`，测试时开启 iOS 系统录屏）
- **高频真实使用网络拓扑（用户核心 4 场景）**：
  1. **宿舍 Wi-Fi ↔ 宿舍 Wi-Fi**（双无线同频半双工空口竞争，实际可用吞吐腰斩且常态抖动 5–25ms，偶发 100–300ms）
  2. **宿舍 Wi-Fi ↔ 手机热点 / 5G 流量**（P2P/IPv6，偶发 100–300ms 波动甚至 1000ms bufferbloat 尖峰）
  3. **PC 连手机热点 ↔ 手机本机**（SoftAP 极浅 TX Ring，突发送包易尾丢）
  4. **手机流量 / 同热点 ↔ 热点流量**（蜂窝调度 TTI 突发 + 队列膨胀）

### 2. 本机历史日志分段耗时实证（`host-1797333766.jsonl`, 2367 条样本）
| 分段 | 实测 p50 / p99 | 结论 |
| :--- | :--- | :--- |
| `cap_p50_ms`（WGC 采集） | **`0.11 – 0.23 ms`** | 极快，零瓶颈 |
| `enc_p50_ms` / `enc_p99_ms`（RTX 3060 NVENC） | **`1.98 – 3.44 ms` / `3.13 – 5.94 ms`** | 极快，零瓶颈（录屏中也从未触发 `headroom_fps_guard`） |
| `dec_p50_ms` + `present_p50_ms`（iPhone 15 Pro） | **`0.33 – 0.61 ms` + `4.5 – 8.6 ms`** | 硬解极快（但当前仅测入队耗时） |
| **`net_fec_p50_ms` / `net_fec_p99_ms`** | **`61.8 – 94.3 ms` / `188.6 – 393.5 ms`** | **超过 90% 的帧延时爆炸全部来自发送缓冲/CC/Pacer/无线空口排队！** |
| **控制面分裂脑（Split-Brain）实证** | **`398 / 2367` 条（16.8%）** | `bitrate_target_kbps`（如 `14000`）远超 `NetSqc.total_budget_kbps`（如 `8518`） |

### 3. 录屏实测关键现象摘要（`02:39`, 局域网直连 `联通宿舍wifi`）
- `00:00–00:11`（`高清 14M / 90fps / 1440P`）：实际码率狂飙至 **`23.4–27.8 Mbps`**（超发近 2 倍），FPS 跌至 `12 fps`，`frm.` 飙至 `84 ms`，`0.0% loss`。
- `00:12–00:17`（切 **`自动 智能`**）：完全不降码率/不降分辨率，仍以 `20–25 Mbps` 硬灌，FPS 暴跌至 **`8 fps`**，`frm.` 飙至 **`138 ms`**。
- `00:18–00:32`（切 **`流畅 6M / 1440×810`**）：1 秒内满血恢复 **`86–90 fps`**、**`10–12 ms frm.`**、零花屏。
- `00:45–00:48`（同为 `1440P · 高清` 静态字幕）：稳定跑满 **`88 fps / 13 ms frm.`**（证伪分辨率算力瓶颈）。
- `00:56–01:38`（`超清 24M` → `原画 40M` → `4K 60M` → `144帧`）：所有档位吞吐全部撞死在 **`~20–28 Mbps`**，FPS 跌至 **`6–14 fps`**，`frm.` 飙至 **`87–129 ms`**。
- `01:58–02:37`（`超清 24M / 60帧`）：依然跌至 `10–26 fps / 115 ms frm.`，并在 **`0.0% loss`** 下集中爆发**严重 HEVC 切片/宏块花屏**（`02:08` 右肩、`02:27–02:28` 精确限定在底部 1/4 水平条带的字幕区彻底乱码、`02:33–02:36` 面部涂抹与金色方块残影）。

---

## 二、已确认的 10 大根因与精确代码定位

| 编号 | 级别 | 问题本质 | 精确源码定位 |
| :--- | :--- | :--- | :--- |
| **P0-1** | 致命 | **单环 CC 分裂脑 + Wi-Fi LAN `q_th=4ms` 误杀**：`NetSqc` 对所有 `LanDirect`（含宿舍 Wi-Fi）用 `q_th=4.0ms`，40ms 高频退让将 `total_budget_kbps` 砸至 6M 并写入 `MediaCcBridge` 把 QUIC `cwnd` 压死在 `64 KiB`；但 `main.rs` 丢弃 `dec.video_bitrate_kbps` 仍由旧 `Governor` 维持编码器 14M–60M 狂灌！ | `crates/qlink-media/src/sqc.rs:494-535`<br>`crates/qlink-host-win/src/main.rs:4720-4760, 4860-4970`<br>`crates/qlink-net/src/congestion_cc.rs:265-347` |
| **P0-2** | 致命 | **NVENC `enableMaxQP=1` + 极低 `maxQP`（10/12/15/18）覆盖码率上限**：`14M→maxQP=18`, `24M→15`, `40M→12`, `60M→10`，NVENC 文档明确 `maxQP` 优先级高于 `maxBitRate`/VBV，导致 14M 实际飚 27.8M，40M/60M 单帧膨胀到 120–300 KiB 踹爆 `cwnd` 与缓冲。 | `crates/qlink-media/src/operating_point.rs:204-218`<br>`crates/qlink-win-codec/src/nvenc.rs:486-532`<br>`crates/qlink-win-codec/src/nvenc_ffi.rs:342-358` |
| **P0-3** | 致命 | **Host 背压丢帧 + 350ms IDR 停摆死循环 + `frm.` 延迟爆炸**：`queued > limit` 返回 `Ok(0)` 后 `dropping=true` 死等 350ms 才出 IDR；且 `send_ts_ms_low` 在入队 Pacer/quinn 前打标，在队列滞留 60–120ms 使 `frm.` 飙至 138ms 而 `quinn.rtt()` 仍报 8ms、Viewer 仍报 `0.0% loss`。 | `crates/qlink-core/src/host.rs:430-450`<br>`crates/qlink-host-win/src/main.rs:2276-2316, 2520-2630`<br>`crates/qlink-media/src/telemetry.rs:115-149` |
| **P0-4** | 致命 | **`0.0% loss` 下的 HEVC 切片/宏块花屏（四重叠加）**：① iOS `H264DisplayLayerView` 在 `!isReadyForMoreMediaData` 第 1–2 帧仍强行 `enqueue` P 帧 + 全帧 `CMTime.zero` + `DisplayImmediately`；② NVENC `4-Slice`（正好对应底部 1/4 水平字幕区）+ `LTR (NvEncInvalidateRefFrames)` 与 iOS VideoToolbox DPB 失同步；③ `MicroPacer` 驱逐旧 P 帧后仍返回 `Queued` 不通知上游；④ `drained_pending` 在 `qlink-host-win` 全仓零消费。 | `mobile/ios/QlinkViewer/H264DisplayLayerView.swift:598-685`<br>`crates/qlink-win-codec/src/nvenc.rs:199-209, 780-788, 1406-1455, 2000-2045`<br>`crates/qlink-media/src/pacer.rs:574-595` |
| **P1-5** | 严重 | **`measured_rc_fps` 反向放大单帧体积正反馈**：帧率跌至 15–30fps 时回写 `frameRateNum=rc_fps`，NVENC 将单帧预算放大 3–6 倍并频繁触发 `drain_all + nvEncReconfigureEncoder`（甚至 `resetEncoder|forceIDR`）。 | `crates/qlink-host-win/src/main.rs:6233-6295`<br>`crates/qlink-win-codec/src/nvenc.rs:2142-2149` |
| **P1-6** | 严重 | **`自动（智能）` 模式在 Wi-Fi LAN 失明**：Host 端丢帧/缓冲堆积/队列延迟未喂给 `Governor`/`OperatingPointSelector`，导致 8fps/138ms 下死守 1440P + 25M。 | `crates/qlink-host-win/src/main.rs:2372, 2621, 4677-4699, 4860-4970` |
| **P1-7** | 严重 | **100–300ms 波动与 1000ms 尖峰恢复慢（双无线/热点/5G 场景）**：`LanDirect` 未区分有线 vs Wi-Fi/热点；遇到 1000ms 蜂窝/宿舍出口 bufferbloat 时，若队列已排空过慢或 `tx_base_rtt_ms` 漂移、VBV 过大，会导致持续 100–300ms 抖动滞留。 | `crates/qlink-host-win/src/main.rs:2350-2510`<br>`crates/qlink-media/src/sqc.rs:490-580` |
| **P2-8** | 中度 | **`144帧` UI 与 iPhone 120Hz 硬件上限错配、`4K 60M` 档位在 1440P 屏显示 `1440P · 4K` 语义混淆**。 | `mobile/ios/QlinkViewer/Remote/RemoteActionDrawer.swift:620-670`<br>`mobile/ios/QlinkViewer/Remote/RemoteOverlaysAndModals.swift:20-28` |
| **P2-9** | 中度 | **iOS 本地解码背压未上报 `local_drop_frames`**，导致 3-Domain 隔离在 iOS 端半瘫痪。 | `mobile/ios/QlinkViewer/H264DisplayLayerView.swift:314-322, 604-616`<br>`crates/qlink-mobile-ffi/src/lib.rs:4700-4725` |
| **P2-10** | 中度 | **HUD 诊断信息不足**：点击展开无法看到 `cap/enc/net/dec` 四段耗时、`cwnd` 与 Host 丢帧状态。 | `mobile/ios/QlinkViewer/Remote/RemoteOverlaysAndModals.swift:80-115` |

---

## 三、分步骤落地实施清单（可直接按序编码执行）

### Step 1：核心单环拥塞控制与 Wi-Fi / 热点 / 5G 自适应（`qlink-media` + `qlink-net` + `qlink-core`）
1. **`crates/qlink-media/src/sqc.rs`**：
   - 在 `NetSqc` 中根据 `baseline_rtt_ms`（及 `is_wireless_lan` / `hotspot_link` 标记）区分 **有线 LAN**（`baseline_rtt < 2.5ms`: `q_th = 6.0ms, g_th = 18.0`）与 **Wi-Fi / 热点 LAN**（`baseline_rtt >= 2.5ms`: **`q_th = 22.0ms, g_th = 30.0`**, 需连续 **2 个采样窗口**超阈值才退让，`beta ∈ [0.85, 0.96]`，恢复门限 `q_est <= 10.0ms && gradient <= 5.0`）。
   - 对 **Direct P2P / 5G 蜂窝**（100–300ms 波动与 1000ms bufferbloat）：将 `q_th` 提升至 `28.0ms`（避免 5G 正常 15–25ms TTI 抖动误触发锯齿），同时在 `q_est >= 120ms`（进入 bufferbloat 风险区）时快速平滑泄压（`beta = 0.72`），防止延迟一路滚雪球飙到 1000ms！
2. **`crates/qlink-net/src/congestion_cc.rs`**：
   - 修复 `compute_single_loop_window()`：`min_cwnd` 在媒体流上提升至 **`256 KiB`**（`max(16 * mtu, 256 * 1024)`），且公式改为 `((target_bps / 8.0) * rtt_s.max(0.016) * 1.50).clamp(min_cwnd, MAX_MEDIA_CWND_BYTES)`，彻底杜绝单帧 1440P 拆 4 RTT 阻塞。
3. **`crates/qlink-media/src/pacer.rs` & `crates/qlink-core/src/host.rs`**：
   - `EnqueueOutcome` 新增 `EvictedPriorPFrame`：当 `MicroPacer` 满载驱逐旧 P 帧时，同时清空队列中依赖该旧帧的后续 P 帧并返回 `EvictedPriorPFrame`，让 `host.rs` / `video_tx_task` 立刻置 `dropping = true` 并申请 IDR，严禁发送已断链 P 帧。
   - 在 `host.rs` 暴露 `wifi_lan_detected(&self) -> bool`（`hotspot_link || rtt_ms >= 2.5`）及本窗口 `backlog_drop_count` 给控制闭环。

### Step 2：NVENC 码控与 `rc_fps` / `drained_pending` 彻底重构（`qlink-win-codec` + `qlink-media` + `qlink-host-win`）
1. **`crates/qlink-media/src/operating_point.rs` & `crates/qlink-win-codec/src/nvenc.rs` & `nvenc_ffi.rs`**：
   - 修正 `qp_bounds_for` 与 `initial_nvenc_qp_bounds`：
     - `>= 50M`: `(8, 32)`；`>= 34M`: `(10, 34)`；`>= 20M`: `(12, 36)`；`>= 11M`: `(14, 38)`；`< 11M`: `(16, 42)`（或高动态下由 VBV 严格控码，**彻底废弃 `maxQP = 10/12/15/18`**）。
   - 收紧 `compute_nvenc_rc_params`：
     - `max_bps = avg_bps * 1.15`（不再放任 `1.45x` 暴冲）；
     - `vbvBufferSize` 收紧至 **`1.2 – 2.0 帧`**（例如 `((avg_bps / clamped_fps.max(30)) * 3 / 2).clamp(250_000, 2_500_000)`，弱网/紧 VBV 时 `1.0 帧`）；
     - 在非有线千兆（Wi-Fi LAN / 热点 / P2P / Relay）开启紧 VBV 或 CBR-like 限峰（参考 Sunshine），消除 100–1000ms bufferbloat 突发尖峰。
2. **`crates/qlink-win-codec/src/nvenc.rs`**：
   - `compute_slice_config`：对移动端（或默认 HEVC < 4K120）优先采用 **Single-Slice `(0, 0)`**（可通过 `QLINK_NVENC_SLICES=4` 显式开启），提升压缩效率 3–6% 并根除底部 1/4 水平条带割裂花屏。
   - `LTR` 门控：仅在明确协商支持可靠 DPB 锚点追踪的客户端启用 `LTR`；对 iOS `AVSampleBufferDisplayLayer` 路径默认走**紧 VBV 快速 IDR**（LAN 80–120ms 冷却），杜绝 VideoToolbox DPB 失同步花屏。
3. **`crates/qlink-host-win/src/main.rs`**：
   - **修复 `measured_rc_fps` 正反馈**：`rc_fps` 固定锚定 `cur_enc_fps`（不再在拥塞掉帧时降回 15/30fps 放大单帧体积，且取消每秒因 `rc_fps` 抖动导致的 `drain_all + nvEncReconfigureEncoder`）。
   - **清理 `drained_pending` 盲区**：在 `VramEncodeWorker` 任何调用 `set_rate_and_qp` / `invalidate_ref_frame` / `reconfigure_resolution` 后消费并 `fanout` `take_drained_async_outputs()`，确保 0 静默吞帧。
   - **统一单环控制面（消灭分裂脑）**：
     - 无论 `Auto` 还是 `Manual`，写入 `MediaCcBridge` 的速率恒满足 `cc_budget >= target_bitrate * (1 + fec_ratio) * 1.35`；
     - 解除 `video_tx_task` 与 `Telemetry` 中对 `Wi-Fi LAN` 的一刀切免检：当 `Wi-Fi LAN` 持续出现 `backlog_drop >= 2` 或 `queue_delay > 35ms` 持续 `>= 500ms` 时：
       - **`Auto` 模式**：平滑下调 `target_bitrate`（`0.82×`）并在低 bpp 下平滑降档分辨率（`1440P → 1080P`），死保 `60–90fps` 与 `< 25ms frm.`；
       - **`Manual` 模式**：启用**链路实测带宽软上限保护（Soft Cap Learning）**，同步平滑约束编码器与 CC 至链路可承载峰值（避免强灌 60M 变 8fps PPT），链路恢复干净后自动回升；
     - 将低 RTT LAN 发生 `backlog_drop` 后的 `dropping` IDR 恢复冷却从 `350ms` 降至 `100ms`（且须等待 `queued_bytes < backlog_limit * 0.4` 后发紧凑 IDR）。

### Step 3：iOS 客户端零花屏解码、3-Domain 遥测接通与 UI/HUD 完善（`qlink-mobile-ffi` + `mobile/ios`）
1. **`mobile/ios/QlinkViewer/H264DisplayLayerView.swift`**：
   - **严禁在 `!displayLayer.isReadyForMoreMediaData` 时强行 `enqueue` P 帧**：遇到未就绪，若是 IDR 则 `flush()` 后入队；若是 P 帧，最多等 1.5ms 复查，仍未就绪则立即 `flush()` + `waitingForKeyframe = true` + 节流请求 IDR + 上报 `onLocalFrameDropped?(1)`。
   - **替换 `CMTime.zero`**：使用真实单调递增的 90kHz `PTS`（基于首帧锚点单调累加）配合 `AVSampleBufferDisplayLayer.controlTimebase`（`CMTimebaseCreateWithSourceClock` + `rate = 1.0`），彻底告别全 `CMTime.zero` 触发的 HEVC 帧间乱序/花屏。（后续可选升级 `VTDecompressionSession` + `CAMetalLayer` 直显。）
   - 当 `H264DisplayLayerView` 收到来自 Host 的 `Hello`/配置时，同步禁用不兼容的 LTR 恢复路径。
2. **`crates/qlink-mobile-ffi/src/lib.rs` + `mobile/ios/QlinkViewer/QlinkBridge.swift`**：
   - 新增 `qlink_client_record_local_drop(client, count)` FFI 接口，打通 iOS 本地解码背压到 `dg_ext_local_drops`。
3. **`mobile/ios/QlinkViewer/Remote/RemoteActionDrawer.swift` & `RemoteOverlaysAndModals.swift`**：
   - 根据 `UIScreen.main.maximumFramesPerSecond` 适配帧率栏（iPhone 15 Pro 展示 `30 / 60 / 90 / 120帧`）；
   - 将 `4K 60M` 预设文案优化为 `极清 60M`（或仅在 `encH >= 2160` 时显示 `4K`），消除 `1440P · 4K` 冲突；
   - 在 HUD 展开态增加一行精简分段耗时（`enc Xms · net Xms · dec Xms`），方便用户后续一键核验全链路状态。

---

## 四、自动化单测与真机验收清单

1. **Cargo 回归单测（实施完成后必跑）**：
   - `cargo test -p qlink-media -p qlink-net -p qlink-core -p qlink-win-codec`
   - 新增专项单测：
     - `sqc_wifi_lan_jitter_does_not_crush_budget_to_6mbps`
     - `sqc_5g_bufferbloat_1000ms_rapid_drain_without_oscillation`
     - `media_cc_cwnd_respects_256kib_floor_and_single_loop_invariant`
     - `pacer_eviction_signals_broken_chain_to_caller`
     - `nvenc_qp_bounds_never_lock_max_qp_below_30`
2. **真机实测验收（iPhone 15 Pro + RTX 3060 笔记本 + 宿舍 Wi-Fi / 热点 / 5G）**：
   - **宿舍 Wi-Fi ↔ 宿舍 Wi-Fi（1440P《仙逆》打斗场景）**：
     - `高清 14M / 90fps`：实测码率稳在 `12–16 Mbps`，`FPS >= 80–90`，`frm. <= 22 ms`，0 花屏；
     - `自动 / 90fps`：空口拥塞时 `<= 3s` 自动稳帧（`>= 60 fps`，`frm. <= 25 ms`），绝不出现 `8 fps / 138 ms`；
     - `原画 40M / 极清 60M`：自动贴近宿舍 Wi-Fi 物理上限稳流，不崩盘、不花屏；
   - **宿舍 Wi-Fi ↔ 5G / 手机热点（100–300ms 抖动 & 偶发突发）**：
     - 延迟压制在正常波动带内，突发后 `<= 1.5s` 迅速回落，不再滚雪球飙升至 `1000 ms`；
     - 全程零持续性 HEVC 宏块/底部条带花屏。
