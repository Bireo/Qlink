# Qlink v2.0 底层架构彻底重构与超越 UU 远程开发方案

> **决策基线**：基于 7 份专题分析（`00`–`06`）、当前仓库主干实测（`48a327b`）以及 7 轮 `/grill-me` 架构拍板。
> **发布定位**：**v2.0 强制大版本升级**（彻底卸除 v1.1.x 历史协议包袱，保留 `v1.1.11-final` Git tag 兜底，在 `main` 分支按 6 个强闸门里程碑 M0–M5 持续推进）。

---

## 1. 七大核心架构拍板（唯一真相源）

| # | 决策域 | 拍板方案 | 架构意义 |
|---|---|---|---|
| **1** | **会话拓扑与所有权** | 原生支持多 Viewer（**1 主控 + 最多 3 旁观/协助**），落地 `CaptureRegistry → Rendition(High/Low) → Subscription`；单 Viewer 走 `direct_consumer` 零拷贝直通 | 彻底消灭 N× 采集/编码膨胀，单人路径零性能回退 |
| **2** | **传输层拥塞隔离** | 全端（Windows/Android/iOS）强制双 QUIC 拥塞域：**`qlink/2`（交互）+ `qlink-bulk/2`（文件/终端/穿透）** + `LinkCoordinator` 动态配额；Relay 下 bulk 上限 2 Mbps | 传 10 GB 文件、跑终端洪流时，视频/输入延迟硬隔离 |
| **3** | **控制权收口与策略** | 彻底拆除 6 控制器互写，收口为四个唯一所有者：`CaptureRegistry`、`EncodeSQC`/`NetSQC`、`LinkCoordinator`、`SessionRegistry`；采用**零开销内容感知（DirtyRects + 帧大小波动 + 输入活跃度）+ 用户意图档（智能/办公锐利/电竞极速/省电）** | 消除参数互搏振荡；把控制轴从“固定像素赌带宽”扭转为“bpp + 意图锚定工作点” |
| **4** | **编解码与异构兼容** | **HEVC 8-bit 4:2:0** 为全端主力；高配桌面自动解锁 **HEVC 4:4:4 / AV1**；混连老旧 H.264 设备由 **Low Rendition 切 H.264 兜底**不拖累 High；**NVENC 单实例 `< 2ms` 热切分辨率**；MF 补齐 `MaxQP`/VBR | 补齐移动端 HEVC 代差，桌面端靠 4:4:4 + 零黑屏切档形成反超 |
| **5** | **音频地基与 AEC** | `AudioRegistry` 单采集共享（Opus/ADPCM 双扇出）+ 统一 `SessionClock` + ppm 级时钟漂移重采样与 A/V 锁相；**专用音频 DSP 线程接入 AEC3**（硬约束零网络/视频耦合，移动端可按功耗回退原生 AEC） | 根治 30 分钟后爆音/音画错位，实现扬声器 70% 音量下无回声双向语音 |
| **6** | **v2.0 断代清理与安全地基** | **不兼容 v1.1.x**，彻底清掉历史包袱；Hub 增加 v2.0 最低版本门控；全量落地文件原子提交、离线 Ed25519 更新签名+回滚槽、终端/端口边界、账号 2FA/单会话撤销、隐私屏回退、5 分钟黑匣子诊断包 | 代码量精简 ~20% 历史分支，消除所有数据损坏/供应链/越权隐患 |
| **7** | **执行与验证纪律** | **直接在 `main` 分支按 M0–M5 持续迭代**，每里程碑必过编译 + 单元/红队/弱网 CI 矩阵 + 基准防回退闸门 | 零长分支合并地狱，每步可测、可验收、可二分 |

---

## 2. Qlink v2.0 如何从底层结构性超越 UU 远程（不吹牛，只列可验证差异）

| 维度 | UU 远程（当前优势点） | Qlink v2.0（追平项 + 结构性反超项） | 真实可量化目标（物理上限内） |
|---|---|---|---|
| **画质与文字锐度** | 移动端 H.265、极低带宽分辨率自适应 | **追平**：全端 HEVC + bpp 动态分辨率 + 轻内容感知<br>**反超**：桌面端 **HEVC 4:4:4 真彩文字** + **NVENC 单实例 `< 2ms` 无黑屏热切分辨率** + 单 Pass HLSL Lanczos/CAS 锐化 | 4K@4Mbps 自动落 1080p/900p（bpp 0.04–0.08），文字盲测 ≥4.5/5；移动端 HEVC 同码率省 **25%–40%** 带宽 |
| **端到端与操作延迟** | DXGI 变化即采、LAN 极低自干扰 | **追平**：DXGI/WGC 事件驱动采集 + LAN 轻量 pacer（≤36 片直发）+ 静态 10–15fps 心跳<br>**反超**：**0-RTT 序号仲裁输入**（15% 丢包 10,000 事件零丢失零乱序）+ 原生 Win32 硬件光标透传 | LAN 1080p60 较旧版省 **8–15ms**，玻璃到玻璃 p95 **≤ 22–28ms**；静态桌面带宽 **≤ 150 kbps**、呈现 **10–15 fps** |
| **大流量并发稳态** | 商业中转/限速调度 | **反超**：**物理双 QUIC 拥塞域（`qlink/2` + `qlink-bulk/2`）+ `LinkCoordinator` 200ms 暂停保护** | 1 GB 文件传输 + 4K60 并发，交互 p95 上升 **≤ 10ms**（实测目标 ≤ 5ms） |
| **多端协助与效率套件** | 成熟多人/文件 | **反超**：`CaptureRegistry + High/Low Rendition`（2 人观看 GPU ≤ 1.3×）、ConPTY 断线存活 256KiB 回放、BLAKE3 原子续传、16-bit 能力矩阵审计 | 慢 Viewer（1 Mbps）存在时，主控端 p95 波动 **< 2ms**；上传中断 0 原文件损坏 |
| **安全与部署主权** | 中心化闭源云服务 | **结构性降维优势**：Ed25519 永久身份 + TLS 1.3 双向 Pinning（**服务端结构上无法解密业务**）+ 离线根密钥签名更新 + 自建 Hub / Cloudflare Workers 双形态 | 零信任 E2EE；篡改更新包 100% 拒绝且可一键回滚 |

---

## 3. 目标系统架构：四个唯一所有者 + 双拥塞域

```mermaid
flowchart TB
    subgraph ControlPlane["唯一控制与信任面"]
        SR["SessionRegistry\n唯一授权者: 16-bit 能力矩阵 + epoch + 审计"]
        LC["LinkCoordinator\n唯一配额者: 交互带宽估计 -> bulk配额/200ms熔断"]
        TP["TuningProfile + FlightRecorder\n统一可配置参数 + 5分钟内存黑匣子"]
    end

    subgraph MediaPlane["Host 共享媒体与所有权管线"]
        CR["CaptureRegistry (key=display_idx)\n每屏 1 线程: DXGI/WGC 变化即采 + DirtyRects + VramInputRing"]
        RH["Rendition: High (direct_consumer 零拷贝)\nEncodeSQC(中/慢环) + NVENC热切/MF + IdrArbiter"]
        RL["Rendition: Low (单帧VRAM CopyResource)\n720p30/H.264或HEVC 兜底慢端/老旧端"]
        AR["AudioRegistry\n1次 WASAPI Loopback -> Opus/ADPCM 共享扇出 + SessionClock"]
        DSP["AudioDspThread (独立线程 0网络耦合)\nAEC3 / 平台原生回退 + 漂移重采样"]
    end

    subgraph SubPlane["每 Viewer 独立发送订阅 (最多 4 路)"]
        SA["Subscription A (Controller)\nNetSQC(快/中环) + MicroPacer + RetransmitRing"]
        SB["Subscription B..D (Viewer/Support)\nNetSQC + 独立队列/FEC/丢帧 (不反压High编码)"]
    end

    subgraph Transport["全端双 QUIC 拥塞域 (v2.0)"]
        QINT["qlink/2 交互连接\n0x11视频 / Opus音频 / 0-RTT输入 / Protobuf控制"]
        QBLK["qlink-bulk/2 大流量连接\nBindBulk签名鉴权 -> 文件0x03 / 终端0x02 / 穿透0x01"]
    end

    CR --> RH
    CR --> RL
    RH -->|"Arc<EncodedFrame>"| SA
    RH -->|"Arc<EncodedFrame>"| SB
    RL -->|"Arc<EncodedFrame>"| SB
    AR --> SA
    AR --> SB
    DSP <--> AR
    SA --> QINT
    SB --> QINT
    LC --> QBLK
    SR -.->|"epoch/能力门控"| SA
    SR -.->|"epoch/能力门控"| QBLK
```

### 3.1 必须严格守住的 12 条系统不变量（编译期 / 运行期 / CI 强校验）

| 编号 | 不变量 | 校验手段 |
|---|---|---|
| **I1** | 每显示器最多 1 个采集线程；单 Viewer 零拷贝 `direct_consumer` 路径不变 | `CaptureRegistry` 断言 + 线程数单测 |
| **I2** | 同时活跃视频编码器 `<= 2`（High + Low），编码线程永不被非主控慢订阅阻塞 | 准入控制单测 + 1 Mbps 慢订阅压测（主控 p95 增幅 `< 2ms`） |
| **I3** | 采集线程持有 D3D11 Immediate Context `< 300 µs` | `max_capture_copy_us` 基准指标 |
| **I4** | **一变量一写手**：码率/分辨率/QP 只归 `EncodeSQC`；发包/FEC/切档只归 `NetSQC`；bulk 配额只归 `LinkCoordinator`；IDR 只归 `IdrArbiter`；权限只归 `SessionRegistry` | S0 `DecisionRecorder` 冲突窗口断言 `conflicts == 0` |
| **I5** | **丢包三域硬隔离**：`transport_loss`（窗口增量）、`fec_unrec`、`local_drop` 严禁混用；本地丢帧绝不降网络码率、绝不加 FEC | `governor` / `sqc` 单元测试 + LAN 1h 0 丢包压测 |
| **I6** | 固定锁顺序：`SessionRegistry → CaptureRegistry → Rendition → Subscription`，严禁跨 `.await` 持锁 | 代码审查 + debug 锁序检查 |
| **I7** | 严格关停顺序：停新订阅 → 停 Pacer → 停 Encode → 停 Capture → 释放 GPU/VRAM；最后订阅离开后 grace 内 0 句柄/VRAM 泄漏 | 10,000 次建销单测 + 8h soak 内存/句柄监测 |
| **I8** | `qlink-bulk/2` 必须通过 `BindBulk` Ed25519 签名绑定已授权主会话；交互 p95 超预算时 200ms 暂停 bulk | 伪造绑定红队测试 + 1 GB 并发压测（交互 p95 增幅 `<= 10ms`） |
| **I9** | 角色/能力撤销在 `<= 1` 帧 / `<= 1` 文件块内生效并取消在途工具流 | 权限撤销竞态注入测试 |
| **I10** | 文件上传/下载与自动更新全部经由 `atomic_commit` / `verify_signed_manifest`（先校验后提交） | 中断上传测试 + 篡改签名包红队测试 |
| **I11** | 音频 AEC3/DSP 独立线程执行，单帧 10ms 处理 `< 2ms`，绝不阻塞采集/网络/视频线程 | 音频压测 + 并发视频延迟回归 |
| **I12** | 所有旧版 v1.1.x 协议分支彻底删除，Hub 与 Host 明确拒绝 `< 2.0.0` 并引导签名更新 | 协议握手拒绝测试 |

---

## 4. v2.0 断代清理清单（直接卸载 ~20% 历史技术债）

趁 v2.0 强制升级窗口，在 **M0/M1** 阶段一次性清理以下历史包袱，杜绝“新旧两套并行导致状态机爆炸”：

1. **媒体线格式清理**（[media.rs](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-proto/src/media.rs)）：
   - 删除旧 `0x10` 22 字节视频头，全端强制 `0x11` v2 头（并扩展 32-bit `session_clock_us` 对齐音画时钟）。
   - 删除无序/单通道旧音频兼容歧义，统一 Opus (`0x20` + `0x28` XOR-FEC) 为默认、ADPCM 仅作为显式低算力备用 rendition。
2. **控制协议强类型化**（[control.rs](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-proto/src/control.rs)、[quality.rs](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-proto/src/quality.rs)）：
   - 废弃 `HostActionKind::Unspecified` + `"quality:auto=0,fps=60..."` 字符串拼装，正式启用强类型 Protobuf：
     - `QualityIntent { mode: Auto|OfficeText|Gaming|PowerSave, max_fps, manual_bitrate_kbps, allow_444, manual_scale_pct }`
     - `CodecFallbackNotice { failed_codec, fallback_codec, reason, decoder_name }`
     - `TelemetryV2`（强制分离 `transport_loss_pct` 窗口增量、`fec_unrec_pct`、`fec_unrec_frames`、`local_drop_frames`、`decode_fps`、`present_fps`、`thermal_state`、`rtt_ms`、五段 P50/P99）
     - `BindBulk { session_id, ts_ms, nonce, ed25519_sig }`
3. **传输与权限清理**：
   - ALPN 升级为 `qlink/2` 与 `qlink-bulk/2`；`qlink/2` 拒绝 `0x01/0x02/0x03` 工具流，消除单连接混跑。
   - 删除 `SessionToolPermissions` 的旧二元字段（`is_controller`/`file_tools` 兼容补丁），全链统一读取 16-bit `Capability` 掩码 + `grant_epoch`。
   - Hub（[qlink-hub](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-hub/src/lib.rs) & [cf-hub](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/deploy/cf-hub/src/index.ts)）在注册/建链握手校验 `protocol_version >= 2`，低于 2 返回结构化 `UpgradeRequired` 错误码驱动客户端自动更新。

---

## 5. 核心子系统底层详细设计

### 5.1 采集与事件驱动管线（`CaptureRegistry` + 变化即采 + 轻内容感知）
- **新增模块**：`crates/qlink-host-win/src/capture_registry.rs`、`crates/qlink-media/src/content_probe.rs`。
- **单采集多线程共享**：
  - `CaptureRegistry` 以 `display_index: u32` 为键持有 `Arc<DisplayCapture>`，引用计数归零后保持 10s grace 再停机。
  - **零拷贝直通（不变量 I1）**：首个活跃 Rendition 标记为 `direct_consumer`，直接从 `VramInputRing` 零拷贝送编码器；当存在第二路 `Low Rendition` 时，次级消费者在 `acquire` 后执行一次 VRAM 内部 `CopyResource`（实测 `< 0.3ms`）后立刻释放槽位，不改变单 Viewer 热路径。
- **彻底重构采集节拍**（消除 0.5–1 帧白等）：
  - 删除 DXGI/WGC 路径的前置 `cadence.delay` 睡眠！改为 `CaptureRateLimiter`（令牌桶 + `vsync_slack = 1.5ms`）：空闲后画面一旦变化，`AcquireNextFrame(wait_ms)` 在 `< 0.5ms` 内立刻唤醒送编码；仅在 144Hz/240Hz 显示器变动超过目标 `target_fps` 时，按令牌缺口限流并采用 latest-wins 跳过中间冗余帧。
  - WGC 在 `FrameArrived` 回调里 `Condvar::notify_one()`，实现同等事件驱动；GDI 保留固定节拍。
- **静态桌面轻量心跳**（替代 333ms 3fps 保活）：
  - 交互间隙（最后一次桌面变化 `< 5s`）：**15 fps**（67ms）；
  - 持续静止（`>= 5s`，LAN/P2P）：**10 fps**（100ms）；Relay/省电档：**5 fps**（200ms）。
  - 全 Skip-MB 小 P 帧实测仅 **60–150 kbps**，同时确保光标/时钟连贯、编解码器热态、遥测窗口样本稳定。
- **零开销内容感知（`content_probe.rs`）**：
  - 从 DXGI `GetFrameDirtyRects` / `GetFrameMoveRects` 提取每帧变化像素面积比 `damage_ratio`（0.0–1.0），结合最近 1s 编码帧字节均值与输入活跃度，零 GPU 额外开销输出 3 态：`Static`、`OfficeText`（小面积高频变化/滚动/打字）、`Motion`（大面积连续变化：视频/游戏），喂给 `EncodeSQC`。

### 5.2 共享编码与画质超越引擎（`Rendition` + `BppOperatingPoint` + NVENC 热切）
- **新增模块**：`crates/qlink-host-win/src/rendition.rs`、`crates/qlink-media/src/operating_point.rs`。
- **异构多端 High / Low 双 Rendition 规则**：
  - `High Rendition`：服务主控端及高能力订阅者。默认 **HEVC 8-bit 4:2:0**；当所有订阅者均确认支持且处于桌面高画质/办公锐利意图时，解锁 **HEVC 4:4:4（真彩无损文字）** 或 **AV1**；分辨率上限硬约束为 `min(src_monitor, cfg_max, max_subscriber_cap)`（彻底消灭给 1440p 手机编 4K）。
  - `Low Rendition`（按需懒创建，无订阅 5s 销毁）：服务弱网慢订阅者（目标 720p30 / 1.5 Mbps）**或老旧仅支持 H.264 的终端**（自动选 H.264 编码），做到“老设备/慢设备绝不拖累 High 路”。
- **以 `bpp` 与内容/意图为锚的工作点选择器（`operating_point.rs`）**：
  - 核心公式：$\text{bpp} = \frac{B_{\text{kbps}} \times 1000}{W \times H \times \text{fps}}$
  - 分编码与意图的目标区间（带迟滞防抖：降档持续 3s、升档干净 8s、切后冷却 4s）：
    - **OfficeText / 办公锐利**：优先保分辨率、允许先降帧率（60→45→30）再降分辨率；H.264 目标 `bpp 0.065–0.095`，HEVC `0.035–0.055`，压低 `maxQP`。
    - **Motion / 电竞极速**：优先保 60/120fps，允许先降分辨率（100%→85%→75%→50%）保流畅；H.264 `bpp 0.045–0.070`，HEVC `0.025–0.045`。
    - **PowerSave / 移动端省电**：锁上限 1080p60（或 720p60）、HEVC 优先、码率封顶 8–10 Mbps。
- **编码器硬核升级**（[nvenc.rs](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-win-codec/src/nvenc.rs)、[mf_h264.rs](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-win-codec/src/mf_h264.rs)）：
  - **NVENC 单实例 `< 2ms` 热切分辨率**：初始化时将 `maxEncodeWidth/maxEncodeHeight` 设为显示器上限而非当前分辨率，新增 `reconfigure_resolution(w, h, bitrate, qp_bounds)` 调 `nvEncReconfigureEncoder(forceIDR=1)` + `GpuConverter` 目标纹理切换，**零会话重建、零黑屏、零多实例显存浪费**！
  - **MF MFT 调优**：补充 `CODECAPI_AVEncCommonMinQP(16)` / `MaxQP(38 AVC / 40 HEVC)`、基准验证 Peak-Constrained VBR 与 `QualityVsSpeed(50–60)`，并实现后台双槽原子切换（make-before-break）把切档停顿压到 1 帧以内。

### 5.3 控制权彻底收口（`EncodeSQC` + `NetSQC` + `IdrArbiter` + `TuningProfile`）
- **新增模块**：`crates/qlink-media/src/sqc.rs`、`crates/qlink-media/src/idr.rs`、`crates/qlink-media/src/tuning.rs`。
- **彻底拆除 6 控制器互写**：
  1. **`NetSQC`（每 Subscription，快环 1–100ms + 中环 0.2–3s）**：
     - 唯一决策：发包速率、`fec_ratio`（受 `video_kbps + fec <= wire_budget` 总预算约束）、NACK、订阅 High↔Low 切换、订阅级帧率裁剪。
     - **丢包三域硬隔离**：
       - 真实传输丢包（`transport_loss_pct` 窗口增量）+ RTT 队列膨胀 → 驱动拥塞退避与 FEC；
       - **单帧死区**：`transport_loss < 1%` 且单窗口 `fec_unrec_frames <= 1` 且无 RTT 膨胀 → 忽略；
       - **LAN 豁免**：`is_lan` 下连续 2 窗口真丢包 `>= 2%` 或连续 3 窗口队列延迟 `+25ms` 才温和退避 `-15%~-25%`；LAN 自动起步收敛为 **6–12 Mbps**（按分辨率），自动上限 **15–25 Mbps**，静态桌面实际码率 `< 55% cap` 时禁止虚高爬坡；
       - **本地解码背压**：`local_drop_frames > 0` 且 `transport_loss < 0.5%` → 绝不加 FEC、绝不按网络拥塞腰斩码率，改为向 `EncodeSQC` 或本地订阅切 Low/降帧率。
  2. **`EncodeSQC`（每 Rendition，中环 0.5–3s + 慢环 5–60s）**：
     - 仅听取 `primary`（Controller 或最早订阅者）的 `NetSQC` 可用带宽估计 + `content_probe` + 用户 `QualityIntent`，唯一决策 `(codec, width, height, fps, bitrate, qp_range)`。
  3. **`IdrArbiter`（每 Rendition 唯一）**：合并 150ms(LAN)/350ms(P2P)/600ms(Relay) 窗口内所有 IDR 请求（含新订阅加入、`MicroPacer` 溢出反馈、接收端 `RequestIdr`），存在在途未确认 IDR 时抑制重复触发，彻底根治 IDR 风暴。
  4. **统一轻量 `MicroPacer`**（联动改造 [host.rs](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-core/src/host.rs#L328-L361) 与 [pacer.rs](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-media/src/pacer.rs#L295-L315)）：
     - LAN 直发上限从 256 片收紧到 **36 片（~42 KB）**；`> 36` 片的大帧/IDR 走 **1.5–4.0 ms LAN 轻量分散窗口**（同步修复 `pacer.rs:295` 的二次短路），彻底消除 Wi-Fi 空口微突发；
     - `enqueue_frame_routed` 返回溢出结果，溢出时立刻通知 `DependencyGate` 停发废 P 帧并触发 `IdrArbiter`。
  5. **`TuningProfile`**：所有阈值/迟滞/窗口常量集中定义并支持 `QLINK_TUNING_JSON` 热加载，便于 CI 参数矩阵回归。

### 5.4 双 QUIC 拥塞域与 `LinkCoordinator`（全端落地）
- **新增模块**：`crates/qlink-media/src/link_coordinator.rs`；改造 [identity.rs](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-net/src/identity.rs)、[host.rs](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-core/src/host.rs)、[viewer.rs](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-core/src/viewer.rs)、[qlink-mobile-ffi](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-mobile-ffi/src/lib.rs)。
- **连接模型**：
  - 同一本地复用 UDP `MuxHandle`、同一 Ed25519 身份，先建 `qlink/2`（交互）；建链成功后由客户端按需（或并行懒启动）在同一对端地址发起第二条 QUIC 连接 `qlink-bulk/2`。
  - `qlink-bulk/2` 首条 Bi-Stream 发送 `BindBulk { session_id, ts_ms, nonce, ed25519_sig }`，Host 校验签名 + 活跃会话 + `SessionRegistry` 能力后绑定（复用当前 `grant_epoch`）。
  - 交互路径发生 Relay↔P2P 迁移时，同步通知 `qlink-bulk/2` 随迁或平滑重建。
- **`LinkCoordinator` 动态配额**：
  - `bulk_quota = max(0, (interactive_bw_est - interactive_demand) * 0.8)`（1–3s 更新，20% 迟滞）；
  - 一旦 `interactive_p95 > L_budget`（LAN 25ms / P2P 60ms / Relay 120ms）或出现传输丢包飙升，**立即将 `bulk_quota = 0` 暂停 200ms**，随后按 80% 阶梯恢复；
  - Relay 路由下 `bulk_quota <= 2 Mbps` 硬顶；文件传输在 `qlink-bulk/2` 上支持 2–4 路并行分块流，吞吐最大化且绝不伤交互。

### 5.5 音频共享地基 + `SessionClock` + 零耦合 AEC3 DSP
- **新增模块**：`crates/qlink-host-win/src/audio_registry.rs`、`crates/qlink-media/src/av_sync.rs`、`crates/qlink-media/src/audio_dsp.rs`。
- **单采集共享**：全进程 1 次 WASAPI Loopback 48kHz 立体声采集 → `OpusRendition`（96 kbps + 4 包 XOR-FEC）与按需 `AdpcmRendition`，扇出给所有带 `CAP_AUDIO` 的订阅者。
- **统一时钟与漂移补偿（彻底解决 30 分钟后爆音与口型错位）**：
  - 主机维护单调 `SessionClock`（微秒级 epoch），视频 `0x11` 头与音频包头均携带相对同一 epoch 的时间戳。
  - 接收端 `OrderedAudioReceiver` 持续估算发送/播放时钟漂移（ppm 级），通过线性/Sinc 微重采样动态微调 ±50~500 ppm，将抖动缓冲稳锁在目标深度（如 20–30ms），同时按 `audio_pts - video_pts` 门控视频呈现偏差（超出 ±45ms 触发平滑追帧或单帧保持）。
- **专用线程 AEC3（优先方案，零拖累传输与视频）**：
  - 定义 `AudioDspBackend` trait（`feed_render_ref(&[i16])` + `process_capture_mic(&mut [i16])`），运行在**独立高优音频 DSP 线程**（与 QUIC/视频线程物理隔离，通过无锁环形缓冲交换 10ms PCM 帧，单帧预算 `< 2ms`）。
  - 优先接入 **AEC3 + NS + AGC**（纯 Rust 绑定或静态封装，保证三端一致的 70% 扬声器音量无回声体验）；若移动端触发高热状态或特定平台构建受限，无缝切换至 trait 下的原生后端（iOS `VoiceProcessingIO` / Android `AcousticEchoCanceler`）。

### 5.6 移动端全链路 HEVC + 可观测降级矩阵（Android & iOS）
- **FFI 扩展**（[qlink_mobile.h](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/mobile/ios/QlinkCore/qlink_mobile.h)、[lib.rs](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-mobile-ffi/src/lib.rs)）：
  - 新增 `qlink_client_set_video_caps(codec_mask, max_w, max_h, max_fps)`、`qlink_client_set_quality_intent(...)`、`qlink_client_report_thermal_state(level)`、`qlink_client_request_codec_fallback(codec, reason)`。
  - 同步接入 `qlink-bulk/2` 双连接（移动端文件传输/终端/穿透走独立连接）。
- **Android 升级**：`H264SurfaceDecoder.kt` 重构为 `VideoSurfaceDecoder.kt`（接通 `MainActivity.kt:784` 的 `codec` 参数）：
  - `CodecCapabilityProbe` 探测硬件 `video/hevc` 能力与屏幕原生分辨率；
  - 完整 HEVC Annex-B 解析（VPS=32 / SPS=33 / PPS=34，IRAP=16..21），合并 `VPS+SPS+PPS` 写入 `"csd-0"`，实现 HEVC SPS 分辨率与裁剪解析；
  - 可观测 5 级状态机：`HW_HEVC_LL → HW_HEVC_STD → (发 CodecFallbackNotice 切 H.264) → HW_AVC_LL → HW_AVC_STD → SW_AVC`，每步 1.2s 看门狗 + 持久化设备档位记忆。
- **iOS 升级**：`H264DisplayLayerView.swift` 重构为 `VideoDisplayLayerView.swift`（接通 `RemoteDesktopView.swift:492` 的 `codec` 参数）：
  - `VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC)` 探测；
  - HEVC VPS/SPS/PPS 缓存 + `CMVideoFormatDescriptionCreateFromHEVCParameterSets` + 4 字节大端 HVCC 封装；
  - 修正文档误区：正确检查只读属性 `displayLayer.requiresFlushToResumeDecoding` 并触发 `flush()` + `ResetDecoderBeforeDecoding`，配合 1.2s 首帧看门狗自动回退 H.264；监听 `ProcessInfo.thermalState` 上报热感知状态给 `EncodeSQC`。

### 5.7 全功能安全、完整性与可观测地基
1. **共享完整性原语**（新增 `crates/qlink-core/src/integrity.rs`）：
   - `atomic_commit(temp_path, final_path)`：写 `.qlink-part-<id>` → BLAKE3 全量校验 → `File::sync_all()` → 原子 `rename`（Windows 走 `MoveFileExW(REPLACE_EXISTING | WRITE_THROUGH)`），彻底消灭 [file_transfer.rs:624](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-tools/src/file_transfer.rs#L624) 上传中断毁原文件漏洞，同时补齐目录递归、磁盘剩余空间预检。
   - `verify_signed_manifest(manifest, EMBEDDED_ROOT_PUBKEY)`：更新清单由**离线 Ed25519 根密钥**签名，客户端内置公钥验签 + Windows Authenticode 校验 + 本地 A/B 回滚槽（新版本首次启动自检失败自动回滚）。
2. **工具套件边界加固**：
   - **远程终端**（[terminal.rs](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-tools/src/terminal.rs)）：全局最多 8 个活跃会话、30 分钟空闲自动回收、UTF-8 码点边界安全环形截断、审计事件记录。
   - **端口映射**（[port_forward.rs](file:///e:/AI/Antigravity%20IDE/%E5%8F%8D%E9%87%8D%E5%8A%9B%E5%AF%B9%E8%AF%9D/Qlink/crates/qlink-tools/src/port_forward.rs)）：远端目标白名单策略（协助模式默认拒绝内网段与云元数据 `169.254.169.254` 除非被控端显式授权）、单会话连接上限（64）与空闲超时回收。
   - **剪贴板 & 隐私屏 & 账号**：剪贴板双向独立开关 + 敏感内容提示；隐私屏 `WDA_EXCLUDEFROMCAPTURE` 失败自动回退关屏/验证 Secure Desktop；Hub（`qlink-hub` + `cf-hub`）补齐 TOTP 2FA、活跃设备会话列表/单会话撤销、账号级错误锁定与 v2.0 最低版本门控。
3. **黑匣子诊断包**（`crates/qlink-media/src/diagnostics.rs`）：
   - 内存中常驻最近 5 分钟环形事件记录（工作点变更、SQC 决策、丢包三域时间线、路径迁移、解码器降级、能力拒绝审计），UI 一键导出脱敏 `.qlink-diag.zip`，线上问题无需复现即可定位。

---

## 6. 主干持续迭代执行计划（`main` 分支，M0 → M5 强闸门）

> **开始前一步**：在当前 `48a327b` 上整理干净工作树并打只读安全标签 `git tag v1.1.11-final`。

| 里程碑 | 周期估算（单人 / 双人） | 核心改造任务 | 涉及核心模块 | 强制验收闸门（不达标不进下一程） |
|---|---|---|---|---|
| **M0：v2.0 断代定标与协议底座** | 1 周 / 4 天 | • 打 `v1.1.11-final` tag + 录 4 场景基线<br>• 清理 `0x10` / `quality:` 字符串 / 旧二元权限<br>• 落地 `TelemetryV2`（三域分离 + 修复移动端累计丢包 Bug）、`QualityIntent`、`BindBulk`、`CodecFallbackNotice`、`SessionClock`<br>• 统一三端 HUD + 5 分钟黑匣子诊断环 | `qlink-proto`、`qlink-media/metrics`、`qlink-media/diagnostics`、`qlink-core/viewer`、`qlink-viewer-win`、`qlink-mobile-ffi`、`qlink-hub`/`cf-hub` | ① 三端“传输丢包/本地丢帧/codec/分辨率/bpp”口径 100% 一致；<br>② v1.1.x 握手被明确拒绝并提示升级；<br>③ `cargo test --workspace` 全绿 |
| **M1：安全与功能地基加固** | 1.5–2 周 / 1 周 | • 落地 `atomic_commit` 修复文件上传直写 + 目录递归 + 磁盘预检<br>• 离线 Ed25519 更新签名 + Authenticode + 回滚槽<br>• 终端上限 8 / 30m 回收 / UTF-8 安全环；端口映射 allowlist / 连接上限<br>• 隐私屏 WDA 回退、剪贴板方向开关、Hub 2FA / 单会话撤销 / 账号锁定 | `qlink-core/integrity`、`qlink-tools`、`qlink-advanced`、`qlink-hub`、`deploy/cf-hub`、`apps/desktop` | ① 上传中途强杀进程，原文件 100% 完好；<br>② 篡改更新清单/安装包 100% 拒绝且回滚可用；<br>③ 越权终端/扫描内网端口被能力矩阵与白名单拦截并写审计日志 |
| **M2：共享采集/编码与画质超越** | 3–4 周 / 2 周 | • 落地 `CaptureRegistry`（事件驱动 DXGI/WGC + `DirtyRects` 轻内容感知 + 10–15fps 静态心跳）<br>• 落地 `Rendition(High/Low)` + `direct_consumer` 零拷贝直通 + `Subscription` 扇出（解除 `session_hub` 1v1 硬锁，开放 1 主控 + 3 旁观）<br>• 落地 `BppOperatingPoint` + 读取 Viewer `max_w/h` + **NVENC 单实例 `< 2ms` 热切分辨率** + MF `MaxQP`/VBR + 异构 H.264 落 Low 路 | `qlink-host-win/capture_registry`、`rendition`、`session_hub`、`qlink-win-codec/nvenc`、`mf_h264`、`qlink-media/operating_point`、`content_probe` | ① 单 Viewer 延迟较基线 **下降 8–15ms**、GPU 不回退 > 5%；<br>② 2 Viewer GPU 编码 **≤ 1.3×** 单 Viewer；1 Mbps 慢端不影响主控（p95 +< 2ms）；<br>③ 4K@4Mbps 自动落 1080p/900p 文字清晰；NVENC 切分辨率 `< 5ms` 零黑屏 |
| **M3：全端双 QUIC 拥塞域与音频地基** | 2.5–3 周 / 1.5–2 周 | • 全端落地 `qlink/2` + `qlink-bulk/2` + `BindBulk` 鉴权 + `LinkCoordinator` 动态配额（200ms 暂停保护 + Relay 2M 限速）<br>• 文件传输升级 2–4 并行流<br>• 落地 `AudioRegistry` 单采集共享 + `SessionClock` + ppm 漂移重采样 + A/V 锁相<br>• 独立音频线程落地 `AudioDspBackend`（优先 AEC3，零网络/视频耦合） | `qlink-net/identity`、`qlink-core/host`、`viewer`、`qlink-media/link_coordinator`、`av_sync`、`audio_dsp`、`qlink-host-win/audio_registry`、`qlink-mobile-ffi` | ① 1 GB 文件传输 + 4K60 并发，交互 p95 增幅 **≤ 10ms**；<br>② 60 分钟连续播放无时钟漂移爆音，A/V 偏差 `< ±35ms`；<br>③ 扬声器 70% 音量双向麦克风无啸叫回声，视频延迟零增加 |
| **M4：SQC 控制彻底收口与稳态打磨** | 2–2.5 周 / 1.5 周 | • 拆除旧 6 控制器多头写入，正式切换 `EncodeSQC` + `NetSQC` + `IdrArbiter` + `TuningProfile`<br>• 落地 LAN 起步 6–12M / 上限 15–25M + 静态防虚高爬坡 + LAN > 36 片 1.5–4ms 轻 pacer（修复 `host.rs` + `pacer.rs` 双短路）<br>• 落地丢包三域硬隔离 + LAN 豁免 + 单帧死区 + 本地解码背压降分辨率/帧率<br>• 桌面 UI 升级“意图模式（智能/办公锐利/电竞极速/省电）” | `qlink-media/sqc`、`idr`、`tuning`、`pacer`、`qlink-core/host`、`qlink-host-win`、`qlink-viewer-win`、`apps/desktop` | ① S0 `DecisionRecorder` 写入冲突 **= 0**；<br>② LAN 0 丢包 1 小时压测：**0 次**假拥塞降码率；<br>③ LAN 1080p60 玻璃到玻璃 p95 **≤ 25ms**，静态带宽 **≤ 150 kbps**、呈现 **≥ 10–15 fps**；<br>④ 30ms+1% / 80ms+3% / 150ms+10%+burst 弱网矩阵进 CI，帧恢复 **≥ 99%**、0 IDR 风暴 |
| **M5：移动端 HEVC/双连接与全矩阵发版** | 2.5–3 周 / 1.5–2 周 | • Android `VideoSurfaceDecoder`（HEVC/AVC 双解码 + 5 级可观测降级链 + 功耗热感知）+ 接通 `qlink-bulk/2` 与新意图 UI<br>• iOS `VideoDisplayLayerView`（VideoToolbox HEVC + 降级链 + `ProcessInfo.thermalState`）+ 接通 `qlink-bulk/2`<br>• 全平台 8 小时 Soak 压测 + 混沌注入 + 签名发版 v2.0.0 | `qlink-mobile-ffi`、`mobile/android`、`mobile/ios`、`.github/workflows/release-all.yml` | ① 移动端 HEVC 同码率画质提升 **≥ 25%**（SSIM ≥ +15%）；<br>② 模拟低端机 HEVC 卡死 **1.5s 内无断线切 H.264** 不黑屏；<br>③ 手机 1080p60 连续 10 分钟不发热降频（帧率波动 < 10%）；<br>④ 8h soak 0 句柄/VRAM 泄漏、0 崩溃，三端签名包全绿 |

> **总周期估算**：单人约 **12–15 周**，双人（Rust 底层 + 移动端/UI 并行）约 **7–9 周**。由于断代清理了 v1.1.x 兼容包袱，比带旧兼容层节省约 20% 工期且代码健康度显著更高。

---

## 7. 下一步行动（确认即可进入 M0 施工）

1. **创建基线锚点**：在仓库打 `v1.1.11-final` tag 并同步本蓝图至 `Qlink/docs/Qlink_v2_底层重构与超越方案.md` 作为唯一开发规范。
2. **立刻启动 M0（本机可 100% 实时编译测试）**：
   - 更新 `qlink-proto`（清理 `0x10` / 启用强类型 `TelemetryV2` / `QualityIntent` / `BindBulk` / `CodecFallbackNotice`）；
   - 修复移动端累计丢包 Bug 与桌面端 HUD 真实丢包/codec 口径；
   - 搭建 5 分钟内存黑匣子诊断环 + Hub v2.0 版本门控；
   - 跑通全量 `cargo test --workspace` 并采集 v2.0 施工前基准数据。
