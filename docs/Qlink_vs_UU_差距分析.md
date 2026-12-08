# Qlink vs UU 远程：同路线为什么体验差距大

> 依据：`Qlink` 当前工作区代码实测 + 用户提供的 UU 远程 4.48.1 网络状态截图。
> 结论只对"同一局域网、同一手机、同一画面"的对比负责；跨网络/跨设备对比不成立。

---

## 0. 结论先行

1. **路线相同，实现代际不同。** 两者都是 UDP + 硬件编解码 + DXGI 采集，但 UU 在移动端用 **H.265**，Qlink 移动端**只协商 H.264**——这是画质差距的第一硬伤。
2. **Qlink 的自动画质只调码率，不调分辨率。** 4K 桌面在 4 Mbps 的链路上仍然按 3840×2160 编码，等于把 4K 硬塞进 1080p 的预算里；UU 在 428 Kbps 下必然做了分辨率/内容自适应。
3. **Qlink 的采集是"等节拍再采"，不是"变化即采"。** 固定相位等待天然多出半帧到一整帧延迟：60 fps 多 8–17 ms，27 fps 多 18–37 ms。
4. **Qlink 的"丢包率"在桌面端其实是丢帧率，且直接驱动降码率。** 200 ms 窗口里掉 2 帧就可能被判 33% 拥塞、码率腰斩，而且 Governor 没有局域网豁免。
5. **UU 的 19 ms / 27 fps / 0.0% 并不全是"实测碾压"。** 19 ms 与 Qlink 自己的估算公式 `rtt + 0.35×帧间隔` 算出 18.96 ms 几乎完全一致；27 fps 很可能是"呈现帧率"（含重复帧），Qlink 统计的是"解码新帧"。指标口径不同，不能直接比数字。

---

## 1. 先把这张截图读透

| 字段 | 数值 | 能推出什么 |
|---|---|---|
| 网络延时 | 6 ms | QUIC/UDP RTT，局域网 IPv6 直连的正常水平 |
| 帧延时 | 19 ms | `6 + (1000/27)×0.35 = 18.96`，与 Qlink 移动端估算公式**完全吻合**，大概率是估算值而非玻璃到玻璃实测 |
| 帧率 | 27 | 不是 30/60 的整数档，说明是**实测平均值**，不是固定目标帧率 |
| 带宽占用 | 428.3 Kbps | 428300 ÷ 8 ÷ 27 ≈ **1.98 KB/帧**，这是极低带宽模式 |
| 丢包率 | 0.0% | 网络包丢失为 0；不含解码排队/帧丢弃 |
| 加密通道 | UDP 局域网直连 | 无中转、无公网 NAT，属于最优路径 |
| 编解码器 | 硬编/硬解 | 硬件全链路 |
| 编码模式 | **H.265** | 与 Qlink 移动端的 H.264 形成代差 |
| 采集方式 | DXGI | 与 Qlink 同级 |

**关键判断**：这是一张"UU 在最优网络下、用极低带宽维持可用画面"的截图。它证明了 UU 的**带宽效率与稳定性**，但没有证明它的绝对画质更高——428 Kbps 的码率上限摆在那里，静态文字能看，动态画面一定糊。

---

## 2. 硬差距一：移动端只有 H.264，UU 用 H.265

### 代码事实

- `crates/qlink-mobile-ffi/src/lib.rs:657`：移动端 `Hello.codecs` 只上报 `VideoCodec::H264`。
- `mobile/android/.../H264SurfaceDecoder.kt`：只创建 `MediaFormat.MIMETYPE_VIDEO_AVC`。
- `mobile/ios/.../H264DisplayLayerView.swift:440`：只用 `CMVideoFormatDescriptionCreateFromH264ParameterSets`。
- Windows 控制端则会上报 AV1/HEVC/H.264（`probe_supported_hw_decoders`），所以 **Windows↔Windows 可能走 HEVC，Android/iOS 永远只能 H.264**。

### 影响量化

同码率下 HEVC 相对 H.264 通常有 **25%–50%** 的压缩效率优势；在低码率、文字边缘、渐变背景上差距最大。UU 在 428 Kbps 还能保持可读，H.265 是关键前提之一。

### 为什么这是"实现问题"而不是"平台限制"

Android 5.0+ 与 iOS 11+ 都已普遍支持 HEVC 硬解。Qlink 不用，是因为移动端解码器是照着 AVC 写的（`H264SurfaceDecoder` / H.264 参数集解析），换 HEVC 需要重写解码与参数集处理，不是改一行协商代码。

---

## 3. 硬差距二：码率与分辨率不联动（4K 挤进 4 Mbps）

### 代码事实

- `compute_scaled_dimensions(src_w, src_h, max_w, max_h, scale_pct)` 只使用**用户手动缩放百分比**（25–100）和 CLI 上限（默认 3840×2160）。
- `max_encode_w/h` 只在手动画质命令（`quality:scale=`）或切屏时更新，**自动画质不会改分辨率**。
- 移动端 `Hello` 明确上报 `max_width: 2560, max_height: 1440`，但被控端 `cap_w, cap_h = cfg.max_width, cfg.max_height`（`main.rs:1887`），**从未读取 Viewer 的分辨率能力**。

### 后果

| 场景 | 实际编码 | bpp（bits per pixel per frame） | 观感 |
|---|---|---|---|
| 4K 桌面 @ 4 Mbps（非 LAN 自动起步） | 3840×2160@60 | **0.008** | 严重糊，文字不可读 |
| 4K 桌面 @ 8 Mbps | 3840×2160@60 | 0.016 | 仍明显糊 |
| 1080p @ 4 Mbps | 1920×1080@60 | 0.032 | 可用 |
| 720p @ 1.5 Mbps | 1280×720@60 | 0.027 | 可用 |
| UU 428 Kbps（假设 720p30） | 1280×720@30 | 0.0086（H.265） | 静态可读，动态糊 |

H.264 桌面文字一般需要 **0.05–0.10 bpp** 才算清晰。Qlink 在 4K + 低码率下差了 6–12 倍，这不是编码器不行，是**像素开得太多**。

### 一句话

> Qlink 的自动画质在"降码率"，但没有"降像素"。码率降一半、像素不变，等于清晰度直接减半。

---

## 4. 硬差距三：采集节拍固定相位，天然多 0.5–1 帧

### 代码事实（`main.rs` 采集循环）

```
let delay = cadence.delay(now);      // 先睡到下一个帧边界
if !delay.is_zero() { waiter.sleep_for(delay); }
let capture_started = Instant::now();
// 然后才 AcquireNextFrame / WGC 取帧
```

`FrameCadence` 是固定相位推进：每次从上一个 deadline 加一个帧间隔。好处是 60 Hz 稳定不漂移，代价是**屏幕变化如果发生在节拍中间，必须等到下一个节拍才被采集**。

### 延迟代价

- 60 fps：平均 +8.3 ms，最坏 +16.7 ms。
- 30 fps：平均 +16.7 ms，最坏 +33.3 ms。
- 27 fps：平均 +18.5 ms，最坏 +37.0 ms。

UU 在 27 fps 下报 19 ms 帧延时——如果它也有 18.5 ms 的节拍等待，加上编码/网络/解码根本不可能只有 19 ms。反推：**UU 是"变化即采"，采集由内容驱动，节拍只用于限流**。

### 正确的做法

用 DXGI `AcquireNextFrame` 的阻塞本身作为节拍（有变化立刻返回），只在"超过目标帧率"时才丢弃或延迟；而不是先睡再采。

---

## 5. 硬差距四：静态画面策略相反（3 fps vs 27 fps）

### 代码事实

DXGI 返回 `Timeout`（画面无变化）时，Qlink 只在 `last_emit.elapsed() >= 333ms` 时重发上一帧（`main.rs:3142/3184`）。也就是说静态桌面只发 **约 3 fps** 的保活帧。

### 两种哲学的取舍

| | Qlink | UU（截图推断） |
|---|---|---|
| 静态画面 | 3 fps 保活，带宽≈0 | 27 fps 极小 P 帧，带宽 428 Kbps |
| 带宽 | 极省 | 略费 |
| 观感 | 可能"冻住"，闪烁光标/时钟不连贯 | 始终"活着" |
| 统计 | 200 ms 窗口只有 1–2 帧，噪声极大 | 样本充足，指标稳定 |
| 编解码器状态 | 可能变冷，恢复时要热身 | 始终热态 |

Qlink 的选择在"省流量"上是对的，但在"观感 + 指标稳定 + 快速恢复"上是吃亏的。尤其当 HUD 显示"帧率 3"时，用户会直接判定"卡"。

---

## 6. 硬差距五：拥塞信号用"丢帧率"冒充"丢包率"

### 代码事实

`crates/qlink-core/src/viewer.rs:903-918`：

```rust
let total_frames = frames_in_window + net_dropped_frames;
let loss_percent = if net_dropped_frames == 0 { 0.0 } else {
    let denom = if net_dropped_frames == 1 { total_frames.max(15) } else { total_frames.max(6) };
    (net_dropped_frames as f32 / denom as f32 * 100.0).clamp(0.0, 100.0)
};
```

这不是网络包丢失，是**帧级丢弃比例**。而 `Governor::observe` 直接用它判拥塞：

- 单帧丢失 → 约 6.7% → 超过 `SOFT_LOSS_PERCENT=3.5` → **降 25% 码率**。
- 两帧丢失 → 约 33% → 超过 `CONGESTION_LOSS_PERCENT=8` → **码率腰斩**。
- `observe` 里没有 `is_lan` 的丢包豁免（`is_lan` 只用于 FEC ratio）。

### 后果

局域网上一次本地解码排队、一次 UI 卡顿、一次窗口切换导致的帧丢弃，都会被当成"网络拥塞"，触发降码率 → 画质下降 → 用户以为"网络不稳"。而真实网络可能 0 丢包。

### 口径不一致

- **移动端**：用 `qstats.path.lost_packets / sent_packets`，是真实包丢失（`mobile-ffi/lib.rs:1023`）。
- **桌面 HUD**：用 `dropped_frames / (frames + dropped_frames)`，是丢帧率（`viewer-win/main.rs:2088`）。

同一个产品，两个平台两个口径。用户拿桌面 HUD 和 UU 的"丢包率 0.0%"对比，自然会觉得 Qlink 网络差。

---

## 7. 硬差距六：LAN 20–40 Mbps 的"反向优化"

### 代码事实

- `main.rs:1042`：LAN + 自动画质，**起步 20 Mbps**。
- `governor.rs:63`：`auto_ceiling_for(is_lan=true)` → **40 Mbps**。
- `main.rs:308`：LAN 或 RTT<25 ms 的小 P 帧走 `low_rtt_direct`，**一次最多 256 个分片（约 300 KB）直接突发**，不经 MicroPacer。

### 为什么这是反向优化

- 一个 1080p 桌面，视觉无损大约 8–15 Mbps 足够；4K 也就 20–30 Mbps。
- 40 Mbps 的 UDP 突发会占满 Wi-Fi 空口时间，抬高**同一 AP 下所有流量**的排队延迟，包括 Qlink 自己的 ACK/输入包。
- 手机端要持续解码 20–40 Mbps，功耗、发热、降频接踵而至，反过来又导致解码排队 → 丢帧 → 触发上面的"假丢包"降码率。

UU 在 LAN 只花 428 Kbps，几乎不干扰自己，这是"以稳定性为第一目标"的设计。

---

## 8. 软差距：调参方法论与状态机复杂度

| 维度 | Qlink | UU |
|---|---|---|
| 版本 | 1.1.10 | 4.48.1 |
| 调参依据 | 单机实测（5900HX + RTX 3060）+ 代码推理 | 百万级设备/网络的数据闭环 |
| 自适应策略 | 多层硬编码常量（backlog、grace、ramp、FEC、NAT 超时） | 大概率是服务端/客户端联合的可配置策略 |
| 状态机 | Relay↔P2P 升迁、黑洞救援、make-before-break、抢占重连、IDR 门控、backlog 门控 | 同类机制，但经过多年回归收敛 |
| 移动解码 | 刚加入 1200 ms 卡死看门狗 + 软解回退（+576 行未提交） | 成熟的厂商解码器兼容矩阵 |

Qlink 的每一个机制方向都对，但**组合爆炸**：任意两个自适应器在同一时刻做相反决策，就会表现为"时好时坏"。UU 的优势很大一部分不是算法更聪明，而是**样本量和回归覆盖**。

---

## 9. 哪些是"指标错觉"

| 指标 | Qlink 口径 | UU 口径（推断） | 是否可直接比 |
|---|---|---|---|
| 帧延时 | 移动端 `rtt + 0.35×帧间隔`；桌面 `rtt/2 + 解码耗时` | 与前者高度吻合的估算 | ❌ 都是估算，不是端到端 |
| 帧率 | 解码新帧/秒（静态桌面约 3–5） | 可能是呈现帧率（含重复帧，27） | ❌ 口径不同 |
| 丢包率 | 桌面=丢帧率；移动=真实包丢失 | 真实包丢失 | ⚠️ 桌面不可直接比 |
| 带宽 | 实际接收字节×8/时间 | 同 | ✅ 可比 |

所以"UU 帧率 27、延迟 19 ms"不等于"Qlink 做不到"，而是**两边的尺子不一样**。但这不能成为借口——用户的主观卡顿是真实的，且上面的硬差距足以解释它。

---

## 10. 三个 10 分钟可做的验证实验

1. **验证分辨率是否拖累画质**
   在 Qlink 移动端 HUD / `host_status` 事件里看 `active_width × active_height` 与 `active_bitrate_kbps`。
   如果是 3840×2160 + 4 Mbps，问题确认；手动把缩放调到 50%（1920×1080）再对比，画质应明显提升。

2. **验证编码器是否真的在目标码率**
   看 `encoder_name` 与 `active_bitrate_kbps`。如果显示 20 Mbps 但画面仍糊，问题在缩放/色彩/呈现，不在码率。
   同时对比"自动"与"手动 5 Mbps / 720p"：若手动更低码率反而更清晰，说明 CBR/VBV 或分辨率适配有 bug。

3. **验证"丢包"是不是假丢包**
   同一局域网、0 真实丢包下，打开桌面 HUD 看"丢包率"。若静止画面也出现 >0%，就是丢帧率误判，不是网络问题。

---

## 11. 改进优先级

### P0（画质与带宽，收益最大）

1. **移动端上 HEVC**：Android `MediaCodec` HEVC + iOS VideoToolbox HEVC，按 `Hello.codecs` 协商，H.264 保留为回退。
2. **码率-分辨率联动**：自动模式按目标 bpp（建议 H.264 0.06–0.10、HEVC 0.03–0.06）反推分辨率；低码率自动降到 720p/900p。
3. **读取 Viewer 的 `max_width/max_height`**：至少不要给 1440p 手机编 4K。
4. **QP 上限 + 屏幕内容调优**：MF 设 `CODECAPI_AVEncCommonMaxQP`（如 38–42），NVENC 已有 14–34 可参考；对文字场景降低 `QualityVsSpeed`。

### P1（延迟与观感）

5. **采集改"变化即采 + 超频限流"**：去掉固定相位 sleep，用 DXGI 阻塞作为节拍。
6. **LAN 降码率上限**：自动起点 20 Mbps → 6–8 Mbps，上限 40 → 15 Mbps；按内容动态。
7. **LAN 也走轻量 pacer**：单次突发限制在 32–48 分片，避免 Wi-Fi 微突发。
8. **静态桌面保持 10–15 fps 小 P 帧**：替代 3 fps 保活，让观感和指标都稳定。

### P2（稳定性与工程）

9. **修正 loss 口径**：用真实包丢失 + FEC 不可恢复比例；LAN 与本地队列丢帧硬隔离；Governor 加 LAN 豁免与单帧死区。
10. **常量配置化 + 弱网矩阵回归**：把 backlog/grace/ramp 变成可调参数，用现有 stress suite 做组合回归。
11. **移动解码器兼容矩阵**：把厂商解码器档位、软解回退、看门狗做成可观测的降级链。

---

## 12. 代码证据索引

| 结论 | 文件:行 |
|---|---|
| 移动端只上报 H.264 | `crates/qlink-mobile-ffi/src/lib.rs:657` |
| Android 只建 AVC 解码器 | `mobile/android/.../H264SurfaceDecoder.kt:166,187` |
| iOS 只解析 H.264 参数集 | `mobile/ios/.../H264DisplayLayerView.swift:440` |
| 协商优先级 AV1→HEVC→H.264 | `crates/qlink-win-codec/src/codec.rs:335` |
| 分辨率只受 scale 与 CLI 上限控制 | `crates/qlink-host-win/src/main.rs:170-186` |
| Viewer 的 max_width 未被使用 | `crates/qlink-host-win/src/main.rs:1887` |
| 移动端上报 2560×1440 | `crates/qlink-mobile-ffi/src/lib.rs:660` |
| 先睡节拍再采集 | `crates/qlink-host-win/src/main.rs:3066-3070` |
| 静态画面 333 ms 保活 | `crates/qlink-host-win/src/main.rs:3142,3184` |
| 丢帧率冒充丢包率 | `crates/qlink-core/src/viewer.rs:908-918` |
| Governor 无 LAN 豁免 | `crates/qlink-media/src/governor.rs:202-205` |
| LAN 自动起步 20 Mbps | `crates/qlink-host-win/src/main.rs:1042` |
| LAN 自动上限 40 Mbps | `crates/qlink-media/src/governor.rs:63` |
| LAN 直发最多 256 分片 | `crates/qlink-host-win/src/main.rs:308` |
| 移动端真实包丢失统计 | `crates/qlink-mobile-ffi/src/lib.rs:1023` |
| 桌面 HUD 丢帧率 | `crates/qlink-viewer-win/src/main.rs:2087-2092` |

---

*本文只做差距归因，不构成"UU 全面优于 Qlink"的结论。Qlink 在零拷贝、四级连通、0-RTT 输入、E2EE 等方向上有明确优势；差距集中在移动端编码、分辨率自适应、采集节拍与拥塞信号口径这四件事上。*
