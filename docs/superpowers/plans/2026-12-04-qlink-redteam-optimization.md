# Qlink 全功能红队审查与系统性优化 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修掉 Qlink 在 P2P / 局域网 / 中继三种链路下已确认的 6 个高危缺陷（帧率自适应死代码、音频无序无纠错、关键帧突发洪泛、intra-refresh 被误关、画质命令路径脆弱、锁中毒即进程退出），并把延迟、卡顿、音频撕裂的根因逐条消除。

**Architecture:** 不改整体架构。改动集中在五处：`qlink-media`（新增音频抖动缓冲、`map_fps_decision`、修正 pacer 扩散窗口）、`qlink-proto`（画质命令解析模块）、`qlink-host-win`（消费 Governor 的 FPS 决策、改用共享解析器、intra-refresh 策略）、`qlink-core`（锁健壮性）、`qlink-viewer-win`（音频接入抖动缓冲、只发变化的画质字段）、`qlink-net`（按路由区分的迁移 profile）。协议保持向后兼容：新增能力一律走已有 `Hello` 能力位或 v2 头部标志位。

**Tech Stack:** Rust 2021、quinn 0.11（QUIC Datagram RFC 9221）、reed-solomon-simd、tokio、windows-rs（WASAPI / DXGI / Media Foundation / NVENC FFI）。

**Spec:** 本文件第 1、2 章即规格（红队审查结论 + 复审结论）。

## Global Constraints

- 不引入新的 C/C++ 依赖；音频改动必须保持纯 Rust，或在能力协商后回退到现有 ADPCM。
- 协议向后兼容：旧 Viewer 连新 Host、新 Viewer 连旧 Host 都必须能工作（`Hello.protocol_version` 已存在）。
- 发布档位 `profile.release` 保持 `panic = "abort"`（改它会增大二进制并影响 `lto` 布局），因此热路径禁止新增 `unwrap()`。
- 所有时间预算常量必须能通过现有 `cargo test --workspace` 与 `crates/qlink-media/tests/latency_pipeline.rs`。
- 不得降低现有 FEC / NACK / 参考链门控的严格性去换取帧率。

---

## 第 1 章 红队审查结论（证据均已定位到 file:line）

### P0-1 自适应帧率阶梯是死代码 —— `GovernorDecision.fps` 全库无人消费

`Governor::observe` 返回的 `fps: Option<Option<u32>>` 描述了从 144 到 5 的降帧阶梯（`crates/qlink-media/src/governor.rs:14` `FPS_LADDER`、`:261-270` 降档、`:293-315` 升档、`:332-339` `step_fps`）。但唯一的调用点是 `crates/qlink-host-win/src/main.rs:1919`，它只读了 `decision.bitrate_kbps`：

```rust
// main.rs:1931
if let Some(kbps) = decision.bitrate_kbps { ... }   // decision.fps 被丢弃
```

全库 `grep "decision.fps"` 零命中，`apply_telemetry` 也只有这一个调用者。

**后果**：一旦码率触到 `FLOOR_KBPS = 800`（`governor.rs:12`），Governor 唯一剩下的杠杆就是帧率，而它被丢掉。中继 / 手机热点链路会一直保持链路承载不了的帧率 → 帧积压 → `FrameQueue` 溢出 → `DependencyGate` 断链 → 强制 IDR → 更堵。用户观感正是「切帧率不生效，画面一直卡」。

### P0-2 音频链路完全没有重排、丢包补偿与时钟同步

- Viewer 收到音频数据报后原样入队：`crates/qlink-core/src/viewer.rs:729-738` 用 `try_send` 直接投递，`seq` / `timestamp_48k` 带着但没人读。
- 播放侧按到达顺序解码即写：`crates/qlink-viewer-win/src/main.rs:1049-1057`。
- 没有 FEC、没有 NACK、没有 PLC（丢包隐藏）、没有抖动缓冲。

**后果**：一条 20 ms 的音频数据报丢失 = 20 ms 空洞（沙哑）；两包乱序 =  syllables 反序（「撕扯」）。视频有 RS-FEC + NACK + 参考链门控，音频一样都没有 —— 这正是「视频还能看、声音已经碎了」的原因。

### P0-3 ADPCM 音频独占约 387 kbps，且编码器本身发毛刺

`AUDIO_FRAME_SAMPLES = 960`（20 ms @48 kHz 立体声）编码成 968 字节（`crates/qlink-media/src/audio.rs:3`）：
968 B × 8 ÷ 0.02 s = **387 kbps**。这是 `FLOOR_KBPS = 800` 的 48%，而 Governor 的带宽预算里完全没有音频这一项。

IMA-ADPCM 是 4:1 的差分量化，没有心理声学模型，对音乐/游戏音效天然发硬发毛。`MEDIA_AUDIO_OPUS = 0x20`（`crates/qlink-proto/src/media.rs:11`）协议里已定义、解码器也接受（`media.rs:231`），但**没有任何一处生产它**，且 Viewer 播放侧写死了 `pkt.kind == MEDIA_AUDIO_ADPCM`（`qlink-viewer-win/src/main.rs:1050`），Opus 包会被静默丢弃。

### P0-4 MicroPacer 把关键帧扩散窗口硬压到 28 ms，低带宽下必然 IDR 洪泛

```rust
// crates/qlink-media/src/pacer.rs:225-234
pub fn compute_spread_window(total_bytes: usize, wire_kbps: u32, is_keyframe: bool) -> Duration {
    let target_bps = (wire_kbps.max(1_000) as f64) * 1000.0 * 1.25;
    let raw_ms = (total_bytes as f64 * 8.0) / target_bps * 1000.0;
    let clamped_ms = if is_keyframe { raw_ms.clamp(4.0, 28.0) } else { raw_ms.clamp(2.0, 12.0) };
    ...
}
```

`raw_ms` 本来算的就是「按线速发完需要多久」，但**上限被钉死在 28 ms**。一个 300 KB 的 IDR 在 12 Mbps 中继上需要约 200 ms 线速时间，实际被压进 28 ms → 瞬时约 7 倍超发 → 路径上路由器 / Wi-Fi / 中继的 UDP 队列全部溢出 → IDR 分片成批丢失。

而接收侧 `KEYFRAME_EXPIRE = 320 ms`（`crates/qlink-media/src/fec.rs:26`）等不到完整 IDR → `break_chain` → `need_idr` → 立刻再要一个 IDR → 又是 300 KB 突发。**这是可复现的正反馈死循环**，也是「不管怎么调画质都卡」的直接机制。

### P0-5 intra-refresh 被显式关闭，而它正是低带宽下的正解

```rust
// crates/qlink-host-win/src/main.rs:2050-2053
// Disable periodic 2s intra-refresh sweep (RS-FEC + NACK + on-demand IDR handle loss
// cleanly without periodic VBV-overflow "sharp -> blurry -> sharp" breathing!).
false,
false,
```

这个假设在「IDR 大小 ≤ 码率 × 320 ms」时成立；一旦不成立（P0-4 的场景），on-demand IDR 就是洪泛源。NVENC 侧能力是齐的（`qlink-win-codec/src/nvenc.rs:305` `intra_refresh_active`、`codec.rs:237` `is_intra_refresh_active`、`FLAG_INTRA_REFRESH` 也已定义并在 `main.rs:2231` 打标），只是被关掉了。

### P1-1 `CaptureConfig` 是死协议；画质走的是字符串解析

`grep -rn "CaptureConfig"` 只有定义（`crates/qlink-proto/src/control.rs:60`、`:526`）两处，**没有任何生产/消费代码**。实际链路是 `HostCommand.arg = "quality:auto=0,fps=60,bitrate=14000,chroma=420,scale=100"`（`main.rs:1745`），靠 `split(',')` + `split_once('=')` 手工解析，字段名打错即静默忽略。

### P1-2 任意快捷键都会重发完整画质命令，可能触发编码器重建 + 强制 IDR

`push_ui` 在四个位置被调用（`qlink-viewer-win/src/main.rs:1257 / 1780 / 1880 / 2086`），每次都发完整串。Host 侧 `explicit_bitrate` 只要看到 `bitrate=` 就置真，**auto 模式下也会**（`main.rs:1769-1775`）；`stream_params_changed` 则直接 `force_reconfig_flag` + `force_idr_flag`（`main.rs:1858-1861`）。编码器重建在 MF 路径上是百毫秒级操作并伴随 IDR。

### P1-3 `max_encode_w/h` 每次都被抬到 ≥ 3840×2160

```rust
// main.rs:1840-1845
let (cap_w, cap_h) = (cfg.max_width.max(3840), cfg.max_height.max(2160));
max_encode_w.store(cap_w, Ordering::Release);
max_encode_h.store(cap_h, Ordering::Release);
```

忽略实际采集矩形与用户 `scale`。在 2560×1600 的被控机上会声明一个 4K 上限，并且因为 `cap_w != prev_cap_w` 在连接后多触发一次重建。

### P1-4 `panic = "abort"` + 热路径 `lock().unwrap()` = 一次锁中毒直接杀进程

`Cargo.toml` 的 `[profile.release] panic = "abort"`；`crates/qlink-core/src/host.rs` 有 10 处 `unwrap()`（多为 `Mutex::lock().unwrap()`）。任一线程 panic 污染锁后，其余线程再取锁即 abort —— 整机会话中途消失，而不是断线重连。

### P1-5 Wi-Fi 上一次 400 ms 停顿就会把会话切到中继，且 10 s 才回探

`crates/qlink-net/src/migration.rs:35` `blackhole_rescue_after: 400ms`，`:43-47` `probe_schedule[0] = 10s`。Wi-Fi 信道扫描 / DFS 雷达检测 / 漫游都可能造成 400 ms 静默，切换后要等 10 s 才第一次回探直连，这段时间延迟从 <5 ms 变成 100~300 ms。

### P2 级（记录在案，本计划不改或仅顺手改）

| 位置 | 问题 |
|---|---|
| `qlink-media/src/fec.rs:479-511` | 单个 NACK 位图仅 48 bit，大 IDR（k>48）分散丢包需 2~3 轮才能覆盖，最多 144 片 |
| `qlink-media/src/pacer.rs:297-313` | 队列溢出裁剪在「队首是关键帧且新帧是 P 帧」时 `break`，随后仍 push，队列可短暂超过 `MAX_PACED_QUEUE_SHARDS` |
| `qlink-media/src/fec.rs:421-425` | `hdr.frame_id <= last` 在 u32 回绕后失效（144 fps 连续 331 天） |
| `qlink-win-codec/src/audio.rs:287-342` | 重采样是线性插值且无抗混叠滤波；96/192 kHz「录音室质量」端点会混叠 |
| `qlink-win-codec/src/audio.rs:289` | 每个 WASAPI 包分配一次 `Vec<(f32,f32)>`，音频热路径上的 malloc |
| `qlink-net/src/nic.rs:11-40` | 按子串 `"meta"` 拒绝网卡，理论上会误杀名字含 meta 的物理网卡 |
| `qlink-media/src/fec.rs:144-158` | 每帧为 k+m 个分片各分配一个 `Vec<u8>`，144 fps 下持续分配抖动 |

---

## 第 2 章 对修复方案本身的红队复审（先自攻，再落任务）

| 修复 | 攻击点 | 失效场景 | 计划中的防御 |
|---|---|---|---|
| 启用 FPS 阶梯 | 编码器重建本身会强制 IDR，降帧反而制造洪泛 | 链路差 → 降帧 → 重建 IDR → 更差 | ① 只在 `is_auto_q` 或严重拥塞时生效；② 升档加 4 s 闸门；③ NVENC 走 `instant_bitrate_reconfig` 不重建；④ 单次会话内 FPS 变更最多每 3 s 一次 |
| 音频加 FEC | ADPCM 已占 387 kbps，再加 50% 冗余 = 580 kbps，把带宽问题放大 | 低带宽下音频挤掉视频 | **本计划只做重排+PLC（零带宽开销）**；FEC 必须等 Opus 落地后再加，否则是在错误的带宽基线上做冗余 |
| 音频抖动缓冲 | 缓冲本身增加端到端延迟 | 用户抱怨「声音慢半拍」 | 自适应深度 20→120 ms，按实测抖动收敛；静音 300 ms 后回到最小深度 |
| pacer 放宽 IDR 扩散 | 放宽上限 = 该帧端到端延迟变长 | 首帧 200 ms 才凑齐 | 上限 220 ms 且受 `KEYFRAME_EXPIRE` 约束；同时用 intra-refresh 从源头消灭大 IDR |
| 开 intra-refresh | 已知会导致「清晰→糊→清晰」呼吸感 | 静态画面细节周期性变软 | 仅在 `bits-per-pixel` 低于阈值时开启；周期取 4~6 s 而非 2 s；LAN 不开启 |
| 画质命令只发变化字段 | 旧 Host 不认识 `quality:fps=` 单独出现 | 旧 Host 解析失败 | Host 侧解析本就按 key 独立处理，缺省字段不覆盖；保持 `auto=` 必发 |
| 锁改 `unwrap_or_else(into_inner)` | 吞掉 panic 会掩盖真实 bug | 数据处于不一致状态继续跑 | 仅对纯计数器/配置快照类锁使用；`RetransmitRing` 等状态机锁保持原样 |
| 黑洞判定放宽到 1200 ms | 真断线时切换变慢 | P2P 真挂了多等 800 ms | 仅对 `RouteKind::LanDirect` 放宽；非 LAN 保持 400 ms；首探从 10 s 提前到 3 s |

---

## 文件结构

**新建**
- `crates/qlink-media/src/audio_jitter.rs` —— 接收侧音频重排 + 丢包隐藏（纯 Rust，无新依赖）
- `crates/qlink-proto/src/quality.rs` —— `quality:` 命令解析（Viewer 生产 / Host 消费的共享契约）
- `crates/qlink-media/tests/audio_jitter_red_team.rs` —— 乱序/丢包/抖动对抗测试
- `crates/qlink-media/tests/idr_budget.rs` —— 证明 IDR 扩散窗口按线速计算

**修改**
- `crates/qlink-media/src/lib.rs` —— 挂载新模块
- `crates/qlink-media/src/governor.rs` —— 新增 `map_fps_decision`
- `crates/qlink-media/src/pacer.rs` —— `compute_spread_window` 上限改为按线速
- `crates/qlink-host-win/src/main.rs` —— 消费 `decision.fps`；改用 `parse_quality_command`；`max_encode` 计算；intra-refresh 策略
- `crates/qlink-proto/src/lib.rs` —— 挂载 `quality` 模块
- `crates/qlink-core/src/host.rs` —— 锁健壮性
- `crates/qlink-net/src/migration.rs` —— 按路由区分的黑洞判定与首探间隔
- `crates/qlink-viewer-win/src/main.rs` —— 音频接入抖动缓冲；画质命令只发变化字段
- `crates/qlink-proto/src/control.rs` —— 标注保留 `CaptureConfig`
- `crates/qlink-proto/src/media.rs` —— 标注保留 `MEDIA_AUDIO_OPUS`

> 注：`qlink-host-win` 是纯二进制 crate（`crates/qlink-host-win/Cargo.toml` 只有 `[[bin]]`，无 `src/lib.rs`），
> 其 `tests/` 无法 `use qlink_host_win::...`。因此所有需要单测的纯逻辑都放在**库 crate**里
> （`qlink-media` / `qlink-proto` / `qlink-win-codec`），`main.rs` 只做接线。

---

### Task 1: pacer 关键帧扩散窗口按线速计算

**Files:**
- Modify: `crates/qlink-media/src/pacer.rs:225-234`
- Test: `crates/qlink-media/tests/idr_budget.rs`（新建）

**Interfaces:**
- Consumes: 现有 `MicroPacer::compute_spread_window(total_bytes, wire_kbps, is_keyframe) -> Duration`
- Produces: 同签名，语义变为「不小于线速所需时间，上限 220 ms」

- [ ] **Step 1: 写失败测试**

```rust
// crates/qlink-media/tests/idr_budget.rs
use qlink_media::pacer::MicroPacer;
use std::time::Duration;

#[test]
fn keyframe_spread_covers_wire_time_on_slow_links() {
    // 300 KB IDR over a 12 Mbps relay needs ~200 ms of wire time.
    let spread = MicroPacer::compute_spread_window(300 * 1024, 12_000, true);
    assert!(
        spread >= Duration::from_millis(150),
        "300KB IDR at 12Mbps must be spread over >=150ms, got {spread:?}"
    );
    // ...and must still fit the receiver's 320ms keyframe assembly budget.
    assert!(
        spread <= Duration::from_millis(220),
        "keyframe spread must stay within the KEYFRAME_EXPIRE budget, got {spread:?}"
    );
}

#[test]
fn small_keyframe_on_fast_link_stays_prompt() {
    let spread = MicroPacer::compute_spread_window(40 * 1024, 40_000, true);
    assert!(spread <= Duration::from_millis(16), "small LAN IDR must stay fast, got {spread:?}");
}

#[test]
fn pframe_spread_never_exceeds_a_frame_interval_budget() {
    let spread = MicroPacer::compute_spread_window(120 * 1024, 2_000, false);
    assert!(spread <= Duration::from_millis(16), "P-frames must stay tight, got {spread:?}");
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p qlink-media --test idr_budget`
Expected: FAIL —— 第一个用例得 28 ms，小于 150 ms

- [ ] **Step 3: 改实现**

```rust
// crates/qlink-media/src/pacer.rs
/// Computes pacing dispersion span scaled to wire bitrate.
///
/// The upper bound is a *latency* budget, not a throughput cap: a frame may never be
/// compressed into less wire time than the link needs to carry it, or every router /
/// Wi-Fi / relay queue on the path overflows at once (which is what made large IDRs
/// arrive incomplete and trigger an IDR storm). Keyframes may use up to 220 ms; the
/// receiver's `KEYFRAME_EXPIRE` is 320 ms, leaving >=100 ms for RTT and reassembly.
pub fn compute_spread_window(total_bytes: usize, wire_kbps: u32, is_keyframe: bool) -> Duration {
    let target_bps = (wire_kbps.max(1_000) as f64) * 1000.0 * 1.25;
    let raw_ms = (total_bytes as f64 * 8.0) / target_bps * 1000.0;
    let clamped_ms = if is_keyframe {
        raw_ms.clamp(4.0, 220.0)
    } else {
        raw_ms.clamp(2.0, 16.0)
    };
    Duration::from_secs_f64(clamped_ms / 1000.0)
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p qlink-media`
Expected: PASS，含原有 `micro_pacer_preempts_regular_shards_for_nack_and_smoothly_paces_wan`

- [ ] **Step 5: 提交**

```bash
git add crates/qlink-media/src/pacer.rs crates/qlink-media/tests/idr_budget.rs
git commit -m "fix(media): spread keyframes at wire rate instead of a fixed 28ms cap"
```

---

### Task 2: 让 Governor 的自适应帧率真正生效

**Files:**
- Modify: `crates/qlink-host-win/src/main.rs`（`Telemetry` 分支，约 1904-1944 行）
- Test: `crates/qlink-media/tests/latency_pipeline.rs`（追加用例，非必须改源码）

**Interfaces:**
- Consumes: `HostPeer::apply_telemetry(...) -> GovernorDecision { bitrate_kbps: Option<u32>, fps: Option<Option<u32>>, fec_parity_ratio: f32 }`
- Produces: `target_fps`（`Arc<AtomicU32>`）被真正驱动；`HostStatus.active_fps` 反映实际值

- [ ] **Step 1: 写失败测试**

在 `crates/qlink-media/tests/latency_pipeline.rs` 顶部加一个纯函数测试，先把「FPS 决策如何映射到目标帧率」抽成可测函数：

```rust
use qlink_media::governor::map_fps_decision;

#[test]
fn governor_fps_decision_maps_to_target_fps() {
    // Some(Some(x)) -> step to x; Some(None) -> restore to the user ceiling; None -> no change.
    assert_eq!(map_fps_decision(Some(Some(60)), 144, 144), Some(60));
    assert_eq!(map_fps_decision(Some(None), 60, 144), Some(144));
    assert_eq!(map_fps_decision(None, 60, 144), None);
    // Never let a ladder step exceed the user's ceiling or fall below the floor.
    assert_eq!(map_fps_decision(Some(Some(240)), 60, 144), Some(144));
    assert_eq!(map_fps_decision(Some(Some(3)), 60, 144), Some(15));
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p qlink-media --test latency_pipeline governor_fps_decision`
Expected: FAIL —— `map_fps_decision` 不存在

- [ ] **Step 3: 把决策映射抽到 `qlink-media` 并接入 Host**

```rust
// crates/qlink-media/src/governor.rs（追加）
/// Maps a `GovernorDecision::fps` onto a concrete target frame rate.
/// `None` means "no change"; `Some(None)` means "restore the user's ceiling".
pub fn map_fps_decision(
    decision: Option<Option<u32>>,
    current_fps: u32,
    ceiling_fps: u32,
) -> Option<u32> {
    let ceiling = ceiling_fps.clamp(15, 144);
    match decision? {
        Some(step) => Some(step.clamp(15, ceiling)),
        None => Some(ceiling).filter(|&c| c != current_fps),
    }
}
```

```rust
// crates/qlink-host-win/src/main.rs —— Telemetry 分支，紧接 bitrate 应用之后
if let Some(next_fps) = qlink_media::governor::map_fps_decision(
    decision.fps,
    cur_fps,
    fps_cap,
) {
    // Never let adaptive FPS fight an explicit low-latency LAN session, and never
    // step more than once per 3 s: every FPS change rebuilds the encoder on MF,
    // and a rebuild emits an IDR. An unthrottled ladder would trade a stutter for
    // an IDR storm.
    let allow = if is_auto_q {
        true
    } else {
        t.loss_percent >= 10.0 || effective_rtt_ms >= 200.0
    };
    let stepping_up = next_fps > cur_fps;
    if allow
        && next_fps != cur_fps
        && (!stepping_up || last_fps_step.elapsed() >= Duration::from_secs(4))
        && last_fps_step.elapsed() >= Duration::from_secs(3)
    {
        last_fps_step = Instant::now();
        target_fps.store(next_fps, Ordering::Relaxed);
        video_sender_ctrl.set_rate_hints(cur_br, next_fps);
        tracing::info!(
            from = cur_fps,
            to = next_fps,
            auto = is_auto_q,
            loss = t.loss_percent,
            rtt_ms = effective_rtt_ms,
            "Adaptive FPS step applied"
        );
    }
}
```

同时在该 `select!` 循环外初始化：`let mut last_fps_step = Instant::now() - Duration::from_secs(10);`

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p qlink-media && cargo build -p qlink-host-win`
Expected: PASS 且编译通过

- [ ] **Step 5: 提交**

```bash
git add crates/qlink-media/src/governor.rs crates/qlink-media/tests/latency_pipeline.rs crates/qlink-host-win/src/main.rs
git commit -m "fix(host): apply governor adaptive-fps decisions instead of discarding them"
```

---

### Task 3: 音频接收侧重排 + 丢包隐藏

**Files:**
- Create: `crates/qlink-media/src/audio_jitter.rs`
- Modify: `crates/qlink-media/src/lib.rs`（加 `pub mod audio_jitter;`）
- Modify: `crates/qlink-viewer-win/src/main.rs:1049-1057`
- Test: `crates/qlink-media/tests/audio_jitter_red_team.rs`

**Interfaces:**
- Produces:
  - `AudioJitterBuffer::new() -> Self`
  - `AudioJitterBuffer::push(&mut self, seq: u32, pcm: Vec<i16>, now: Instant) -> Vec<Vec<i16>>` —— 返回按序可播放的 PCM 块（含 PLC 填充块）
  - `AudioJitterBuffer::set_jitter(&mut self, jitter_ms: f32)`
  - `AudioJitterBuffer::depth_ms(&self) -> u32`

- [ ] **Step 1: 写失败测试**

```rust
// crates/qlink-media/tests/audio_jitter_red_team.rs
use qlink_media::audio_jitter::AudioJitterBuffer;
use std::time::{Duration, Instant};

fn frame(v: i16) -> Vec<i16> { vec![v; 1920] } // 960 stereo frames

#[test]
fn out_of_order_packets_are_played_in_sequence_order() {
    let mut jb = AudioJitterBuffer::new();
    let t0 = Instant::now();
    let mut played: Vec<i16> = Vec::new();
    // 3, 1, 2 arrive out of order.
    for (i, seq) in [3u32, 1, 2].into_iter().enumerate() {
        for chunk in jb.push(seq, frame(seq as i16), t0 + Duration::from_millis(i as u64 * 5)) {
            played.push(chunk[0]);
        }
    }
    for chunk in jb.drain_ready(t0 + Duration::from_millis(200)) {
        played.push(chunk[0]);
    }
    assert_eq!(played, vec![1, 2, 3], "audio must never play syllables backwards");
}

#[test]
fn a_lost_packet_is_concealed_not_left_as_silence() {
    let mut jb = AudioJitterBuffer::new();
    let t0 = Instant::now();
    jb.push(1, frame(1000), t0);
    // seq 2 never arrives; seq 3 does.
    jb.push(3, frame(3000), t0 + Duration::from_millis(20));
    let out = jb.drain_ready(t0 + Duration::from_millis(120));
    assert_eq!(out.len(), 3, "gap must be filled with a concealed frame");
    assert_eq!(out[0][0], 1000);
    assert_ne!(out[1][0], 0, "concealment must not be digital silence");
    assert_eq!(out[2][0], 3000);
}

#[test]
fn buffer_depth_is_bounded_and_adapts_to_jitter() {
    let mut jb = AudioJitterBuffer::new();
    jb.set_jitter(90.0);
    assert!(jb.depth_ms() <= 120, "depth must stay bounded");
    jb.set_jitter(0.0);
    assert_eq!(jb.depth_ms(), 20, "clean links collapse to one frame of depth");
}

#[test]
fn a_huge_seq_jump_resyncs_instead_of_stalling_forever() {
    let mut jb = AudioJitterBuffer::new();
    let t0 = Instant::now();
    jb.push(1, frame(1), t0);
    let first = jb.drain_ready(t0 + Duration::from_millis(40));
    assert_eq!(first.len(), 1, "seq 1 plays once the jitter depth has elapsed");
    let out = jb.push(9000, frame(9), t0 + Duration::from_millis(50));
    assert_eq!(out.len(), 1, "a jump past RESYNC_GAP resyncs instead of stalling");
    assert_eq!(out[0][0], 9);
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p qlink-media --test audio_jitter_red_team`
Expected: FAIL —— 模块不存在

- [ ] **Step 3: 实现 `AudioJitterBuffer`**

```rust
// crates/qlink-media/src/audio_jitter.rs
//! Receiver-side jitter buffer and packet-loss concealment for the 20 ms audio stream.
//!
//! QUIC Unreliable Datagrams may arrive out of order or not at all. Playing them in
//! arrival order reverses syllables; dropping them leaves 20 ms holes. This buffer
//! reorders by `seq`, holds an adaptive depth of 20..120 ms, and fills a gap by
//! repeating the previous frame with a short fade instead of digital silence —
//! silence is what makes a lost packet audible as a click.

use crate::audio::AUDIO_FRAME_SAMPLES;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const FRAME_MS: u32 = 20;
pub const FRAME_SAMPLES: usize = AUDIO_FRAME_SAMPLES * 2; // interleaved stereo
const MAX_FRAMES: usize = 8;
const RESYNC_GAP: u32 = 256;
const MAX_CONCEAL_RUN: u32 = 5;

pub struct AudioJitterBuffer {
    frames: BTreeMap<u32, Vec<i16>>,
    /// `None` until the first frame has waited `depth`: only then do we know which
    /// sequence number is the oldest of the opening burst.
    next_seq: Option<u32>,
    depth: Duration,
    last_pcm: Vec<i16>,
    first_push: Option<Instant>,
    conceal_run: u32,
}

impl Default for AudioJitterBuffer {
    fn default() -> Self {
        Self {
            frames: BTreeMap::new(),
            next_seq: None,
            depth: Duration::from_millis(u64::from(FRAME_MS)),
            last_pcm: vec![0; FRAME_SAMPLES],
            first_push: None,
            conceal_run: 0,
        }
    }
}

impl AudioJitterBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adaptive depth: one frame on a clean link, up to 120 ms when jitter demands it.
    pub fn set_jitter(&mut self, jitter_ms: f32) {
        let ms = ((jitter_ms * 2.0) as u64).clamp(u64::from(FRAME_MS), 120);
        self.depth = Duration::from_millis(ms);
    }

    pub fn depth_ms(&self) -> u32 {
        self.depth.as_millis() as u32
    }

    fn conceal(&mut self) -> Vec<i16> {
        // Repeat the last frame with a 1 ms fade so the seam is not a click.
        // Digital silence is what makes a lost packet audible as a dropout.
        let mut out = self.last_pcm.clone();
        let ramp = 48usize.min(out.len() / 2);
        for i in 0..ramp {
            let g = 1.0 - (i as f32 / ramp as f32) * 0.25;
            out[i * 2] = (out[i * 2] as f32 * g) as i16;
            out[i * 2 + 1] = (out[i * 2 + 1] as f32 * g) as i16;
        }
        self.conceal_run = self.conceal_run.saturating_add(1);
        out
    }

    /// Pushes one decoded frame; returns whatever became playable, in sequence order.
    pub fn push(&mut self, seq: u32, pcm: Vec<i16>, now: Instant) -> Vec<Vec<i16>> {
        self.first_push.get_or_insert(now);
        if let Some(expect) = self.next_seq {
            if seq.wrapping_sub(expect) >= RESYNC_GAP {
                // u32 wrap or a huge jump: resync rather than stall audio forever.
                self.next_seq = Some(seq);
                self.frames.clear();
            }
        }
        self.frames.entry(seq).or_insert(pcm);
        self.conceal_run = 0;
        while self.frames.len() > MAX_FRAMES {
            let Some(k) = self.frames.keys().next().copied() else { break };
            self.frames.remove(&k);
        }
        self.drain_ready(now)
    }

    /// Releases every frame that has waited at least `depth`, concealing gaps.
    pub fn drain_ready(&mut self, now: Instant) -> Vec<Vec<i16>> {
        let mut out = Vec::new();
        if self.next_seq.is_none() {
            let Some(started) = self.first_push else { return out };
            if now.saturating_duration_since(started) < self.depth {
                return out;
            }
            // The opening burst has settled: the oldest buffered sequence is the start.
            let Some(&lowest) = self.frames.keys().next() else { return out };
            self.next_seq = Some(lowest);
        }
        loop {
            let Some(expect) = self.next_seq else { break };
            if let Some(pcm) = self.frames.remove(&expect) {
                self.last_pcm = pcm.clone();
                out.push(pcm);
                self.next_seq = Some(expect.wrapping_add(1));
                continue;
            }
            // Gap: only conceal once the newest buffered frame has waited past `depth`.
            let Some((&newest, _)) = self.frames.iter().next_back() else { break };
            let waited = u64::from(newest.wrapping_sub(expect)) * u64::from(FRAME_MS);
            if Duration::from_millis(waited) < self.depth {
                break;
            }
            if self.conceal_run >= MAX_CONCEAL_RUN {
                // Long outage: jump to the newest frame instead of smearing the last one.
                self.next_seq = Some(newest);
                self.conceal_run = 0;
                continue;
            }
            out.push(self.conceal());
            self.next_seq = Some(expect.wrapping_add(1));
        }
        out
    }
}
```

- [ ] **Step 4: 接入 Viewer 播放线程**

```rust
// crates/qlink-viewer-win/src/main.rs，替换 1049-1057 的循环体
let mut jb = qlink_media::audio_jitter::AudioJitterBuffer::new();
while let Some(pkt) = audio_rx.blocking_recv() {
    if pkt.kind != qlink_proto::media::MEDIA_AUDIO_ADPCM {
        // MEDIA_AUDIO_OPUS (0x20) is defined and decodable in the protobuf layer but no
        // producer exists yet. Log it instead of failing silently when a peer sends it.
        tracing::warn!(kind = pkt.kind, "Dropping non-ADPCM audio packet");
        continue;
    }
    if muted_flag.load(std::sync::atomic::Ordering::Relaxed) {
        continue;
    }
    if let Some(pcm) = decode_stereo_adpcm(&pkt.payload) {
        let now = std::time::Instant::now();
        for chunk in jb.push(pkt.seq, pcm, now) {
            let _ = player.write_samples(&chunk);
        }
    }
}
```

- [ ] **Step 5: 运行测试确认通过**

Run: `cargo test -p qlink-media && cargo build -p qlink-viewer-win`
Expected: PASS

- [ ] **Step 6: 提交**

```bash
git add crates/qlink-media/src/audio_jitter.rs crates/qlink-media/src/lib.rs \
        crates/qlink-media/tests/audio_jitter_red_team.rs crates/qlink-viewer-win/src/main.rs
git commit -m "fix(audio): reorder jitter buffer with packet-loss concealment on the viewer"
```

---

### Task 4: 低带宽链路启用 intra-refresh，从源头消灭大 IDR

**Files:**
- Modify: `crates/qlink-host-win/src/main.rs:2040-2054`（编码器工厂调用）
- Modify: `crates/qlink-host-win/src/main.rs`（`StreamConfig` → 传入 `route` 与目标码率）

**Interfaces:**
- Consumes: `qlink_win_codec::codec::open_best_video_encoder_phase3b(..., enable_intra_refresh: bool, full_range_bt709: bool)`
- Produces: 低 bpp 场景下 NVENC 以 intra-refresh 替代周期性全 IDR

- [ ] **Step 1: 写失败测试（纯策略函数）**

```rust
// crates/qlink-win-codec/tests/phase3b_red_team_stress.rs（追加）
#[test]
fn intra_refresh_is_enabled_only_when_keyframes_are_unaffordable() {
    use qlink_win_codec::codec::should_enable_intra_refresh;
    // 1080p144 at 8 Mbps = 0.027 bits/pixel -> IDR unaffordable, use intra-refresh.
    assert!(should_enable_intra_refresh(1920, 1080, 144, 8_000, false));
    // 1080p60 at 40 Mbps on LAN: full IDRs are fine (LAN short-circuits regardless).
    assert!(!should_enable_intra_refresh(1920, 1080, 60, 40_000, true));
    // 1440p144 at 40 Mbps = 0.075 bits/pixel -> full IDRs affordable, no breathing artifacts.
    assert!(!should_enable_intra_refresh(2560, 1440, 144, 40_000, false));
    // 1440p144 at 25 Mbps = 0.047 bits/pixel -> unaffordable again.
    assert!(should_enable_intra_refresh(2560, 1440, 144, 25_000, false));
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p qlink-win-codec should_enable_intra_refresh`
Expected: FAIL —— 函数不存在

- [ ] **Step 3: 实现策略函数并接入**

```rust
// crates/qlink-win-codec/src/codec.rs（追加）
/// Intra-refresh replaces periodic full IDRs with a rolling slice refresh. It removes the
/// multi-hundred-kilobyte keyframe burst that a low-bitrate link cannot deliver inside the
/// receiver's 320 ms assembly budget — but it makes fine detail pulse over the refresh
/// period, so it is only worth it when a full IDR is genuinely unaffordable.
///
/// Threshold: below 0.05 bits per pixel per frame, a full IDR is larger than ~1 s of wire
/// time on the same link and cannot be rescued by FEC or NACK.
pub fn should_enable_intra_refresh(
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    is_lan: bool,
) -> bool {
    if is_lan {
        return false;
    }
    let pixels = u64::from(width.max(1)) * u64::from(height.max(1));
    let bits_per_pixel = (u64::from(bitrate_kbps) * 1000) as f64
        / (pixels as f64 * f64::from(fps.max(1)));
    bits_per_pixel < 0.05
}
```

```rust
// crates/qlink-host-win/src/main.rs:2050 附近
qlink_win_codec::codec::should_enable_intra_refresh(
    enc_w,
    enc_h,
    cur_fps,
    bitrate_kbps,
    route_is_lan,
),
false, // full_range_bt709 unchanged
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p qlink-win-codec && cargo build -p qlink-host-win`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/qlink-win-codec/src/codec.rs crates/qlink-win-codec/tests/phase3b_red_team_stress.rs \
        crates/qlink-host-win/src/main.rs
git commit -m "feat(host): use intra-refresh when a full IDR is unaffordable on the link"
```

---

### Task 5: 画质命令只发变化字段，Host 不再误判为手动码率

**Files:**
- Create: `crates/qlink-proto/src/quality.rs`
- Modify: `crates/qlink-proto/src/lib.rs`（加 `pub mod quality;`）
- Modify: `crates/qlink-host-win/src/main.rs:1769-1775`、`:1840-1845`
- Modify: `crates/qlink-viewer-win/src/main.rs:1187-1214`

**Interfaces:**
- Produces: `qlink_proto::quality::parse_quality_command(&str) -> QualityDelta`
  ```rust
  pub struct QualityDelta {
      pub auto: Option<bool>,
      pub fps: Option<u32>,
      pub bitrate: Option<u32>,
      pub chroma_444: Option<bool>,
      pub scale: Option<u32>,
  }
  ```
- Consumes: 现有 `HostCommand.arg` 字符串协议（Host 已按 key 独立处理，天然支持字段子集）

- [ ] **Step 1: 写失败测试**

```rust
// crates/qlink-proto/src/quality.rs 文件末尾
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_and_partial_commands_both_parse() {
        let full = parse_quality_command("quality:auto=0,fps=60,bitrate=14000,chroma=420,scale=100");
        assert_eq!(full.auto, Some(false));
        assert_eq!(full.fps, Some(60));
        assert_eq!(full.bitrate, Some(14_000));
        assert_eq!(full.chroma_444, Some(false));
        assert_eq!(full.scale, Some(100));

        let partial = parse_quality_command("quality:fps=120");
        assert_eq!(partial.fps, Some(120));
        assert_eq!(partial.bitrate, None, "an absent field must never be overwritten");
        assert_eq!(partial.auto, None);
        assert_eq!(partial.scale, None);
    }

    #[test]
    fn malformed_fields_are_ignored_not_fatal() {
        let d = parse_quality_command("quality:fps=abc,bitrate=,scale=999");
        assert_eq!(d.fps, None);
        assert_eq!(d.bitrate, None);
        assert_eq!(d.scale, Some(100), "scale is clamped, not dropped");
    }

    #[test]
    fn a_non_quality_argument_parses_to_all_none() {
        assert_eq!(parse_quality_command("sys:cad"), QualityDelta::default());
        assert_eq!(parse_quality_command(""), QualityDelta::default());
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p qlink-proto quality`
Expected: FAIL —— 模块不存在

- [ ] **Step 3: 实现 `quality` 模块**

```rust
// crates/qlink-proto/src/quality.rs
//! Parser for the `quality:` argument carried by an `Unspecified` `HostCommand`.
//!
//! Every field is optional. A Viewer that only changed the frame rate sends only `fps=`,
//! and the Host must leave every other parameter untouched — the previous implementation
//! treated a present `bitrate=` as "the user chose a manual bitrate", so a Viewer echoing
//! its full state on every shortcut silently pinned Auto mode to the startup bitrate.

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct QualityDelta {
    pub auto: Option<bool>,
    pub fps: Option<u32>,
    pub bitrate: Option<u32>,
    pub chroma_444: Option<bool>,
    pub scale: Option<u32>,
}

pub fn parse_quality_command(arg: &str) -> QualityDelta {
    let Some(rest) = arg.trim().strip_prefix("quality:") else {
        return QualityDelta::default();
    };
    let mut d = QualityDelta::default();
    for part in rest.split(',') {
        let Some((k, v)) = part.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "auto" => d.auto = Some(matches!(v, "1" | "true" | "on")),
            "fps" => d.fps = v.parse::<u32>().ok().map(|f| f.clamp(15, 144)),
            "bitrate" => d.bitrate = v.parse::<u32>().ok().map(|b| b.clamp(1_000, 50_000)),
            "chroma" => d.chroma_444 = Some(v == "444"),
            "scale" => d.scale = v.parse::<u32>().ok().map(|s| s.clamp(25, 100)),
            _ => {}
        }
    }
    d
}
```

Host 侧改为：
- 用 `parse_quality_command(&cmd.arg)` 取代内联 `split` 循环；
- `bitrate` 仅在 `d.auto != Some(true)` 时写入 `base_bitrate_kbps`；
- `max_encode_w/h` 用实际采集矩形：`(mon_rect.2 * d.scale.unwrap_or(100) / 100).clamp(320, cfg.max_width)`，不再 `.max(3840)`。

- [ ] **Step 4: Viewer 只发变化字段**

`push_ui` 内维护上次发送值，与当前值比较后只拼变化字段：

```rust
#[derive(Clone, Copy, PartialEq, Eq)]
struct SentQuality {
    fps: u32,
    bitrate: u32,
    scale: u32,
    true_color_444: bool,
}
// push_ui 内：
let current = SentQuality {
    fps: target_fps,
    bitrate: br,
    scale: scale_pct.clamp(50, 100),
    true_color_444,
};
let mut parts: Vec<String> = vec![format!("auto={auto_i}")]; // 模式声明，每次都发
if last_sent_quality != Some(current) {
    let prev = last_sent_quality.unwrap_or(current);
    if prev.fps != current.fps {
        parts.push(format!("fps={}", current.fps));
    }
    if prev.bitrate != current.bitrate {
        parts.push(format!("bitrate={}", current.bitrate));
    }
    if prev.scale != current.scale {
        parts.push(format!("scale={}", current.scale));
    }
    if prev.true_color_444 != current.true_color_444 {
        parts.push(format!("chroma={}", if current.true_color_444 { "444" } else { "420" }));
    }
    last_sent_quality = Some(current);
}
let quality_arg = format!("quality:{}", parts.join(","));
```

> `auto` 必须每次都发：它是模式声明而非增量，Host 用它决定是否接受自适应降码率。其余字段缺失时 Host 保持原值。

- [ ] **Step 5: 运行测试确认通过**

Run: `cargo test -p qlink-proto && cargo build -p qlink-viewer-win -p qlink-host-win`
Expected: PASS

- [ ] **Step 6: 提交**

```bash
git add crates/qlink-proto/src/quality.rs crates/qlink-proto/src/lib.rs \
        crates/qlink-host-win/src/main.rs crates/qlink-viewer-win/src/main.rs
git commit -m "fix(quality): send only changed fields; never clobber auto-mode bitrate"
```

---

### Task 6: 锁健壮性 —— 消除 `panic = "abort"` 下的整进程退出

**Files:**
- Modify: `crates/qlink-core/src/host.rs`（10 处 `lock().unwrap()`）

- [ ] **Step 1: 写失败测试**

```rust
// crates/qlink-core/tests/e2e_session.rs（追加）
#[test]
fn a_poisoned_counter_lock_does_not_kill_the_session() {
    use std::sync::{Arc, Mutex};
    let m = Arc::new(Mutex::new(0u32));
    let m2 = m.clone();
    // Poison the mutex from a panicking thread.
    let _ = std::thread::spawn(move || {
        let _g = m2.lock().unwrap();
        panic!("simulated worker panic");
    })
    .join();
    // The host code must still be able to read and write it.
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    *g += 1;
    assert_eq!(*g, 1);
}
```

- [ ] **Step 2: 运行测试确认当前行为**

Run: `cargo test -p qlink-core poisoned_counter`
Expected: PASS（证明 `unwrap_or_else` 可行），随后确认 `host.rs` 中仍是 `unwrap()`

> 该测试依赖 dev profile 的 `panic = "unwind"`（`[profile.release] panic = "abort"` 只作用于 release）。
> 因此这条测试必须用默认 profile 跑，不要加 `--release`。

- [ ] **Step 3: 逐处替换**

对 `fec_ratio`、`pacing_bitrate_kbps`、`pacing_fps`、`last_idr_state` 这类「快照/配置型」锁统一改为：

```rust
.lock().unwrap_or_else(|e| e.into_inner())
```

`RetransmitRing` 的状态机锁（`pacer.rs`）不改 —— 那里数据不一致比崩溃更危险。

- [ ] **Step 4: 运行全量测试**

Run: `cargo test --workspace`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/qlink-core/src/host.rs crates/qlink-core/tests/e2e_session.rs
git commit -m "fix(core): tolerate poisoned counter locks under panic=abort"
```

---

### Task 7: 按路由区分的黑洞判定与更快的首个回探

**Files:**
- Modify: `crates/qlink-net/src/migration.rs:27-54`（新增 `lan()` 与 `set_config`）
- Modify: `crates/qlink-core/src/viewer.rs:689`（LAN 路由确定后切换 profile）
- Test: `crates/qlink-net/src/migration.rs`（内置 `#[cfg(test)]`）

- [ ] **Step 1: 写失败测试**

```rust
// crates/qlink-net/src/migration.rs，追加到已有的 #[cfg(test)] 模块
#[test]
fn lan_profile_waits_longer_before_flipping_to_relay() {
    let lan = PathMigrationConfig::lan();
    assert_eq!(lan.blackhole_rescue_after, Duration::from_millis(1_200));
    assert_eq!(
        PathMigrationConfig::default().blackhole_rescue_after,
        Duration::from_millis(400)
    );
    assert_eq!(lan.probe_schedule[0], Duration::from_secs(3));
}

#[test]
fn lan_profile_reprobes_the_direct_path_sooner() {
    let mut ctrl = PathMigrationController::new(PathMigrationConfig::lan());
    assert_eq!(ctrl.next_probe_interval(), Duration::from_secs(3));
    assert_eq!(ctrl.next_probe_interval(), Duration::from_secs(10));
    assert_eq!(ctrl.next_probe_interval(), Duration::from_secs(30));
    // Saturated at the last entry; must never panic.
    assert_eq!(ctrl.next_probe_interval(), Duration::from_secs(30));

    let mut wan = PathMigrationController::new(PathMigrationConfig::default());
    assert_eq!(wan.next_probe_interval(), Duration::from_secs(10));
}

#[test]
fn switching_to_the_lan_profile_takes_effect_immediately() {
    let mut ctrl = PathMigrationController::new(PathMigrationConfig::default());
    assert_eq!(ctrl.config().blackhole_rescue_after, Duration::from_millis(400));
    ctrl.set_config(PathMigrationConfig::lan());
    assert_eq!(ctrl.config().blackhole_rescue_after, Duration::from_millis(1_200));
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p qlink-net migration`
Expected: FAIL —— `PathMigrationConfig::lan()` 与 `PathMigrationController::set_config` 不存在

- [ ] **Step 3: 实现**

```rust
// crates/qlink-net/src/migration.rs，impl PathMigrationConfig 内
/// LAN-specific profile: a Wi-Fi channel scan, DFS radar check or roaming event can
/// silence a perfectly healthy link for 400-800 ms. Flipping to Relay on that costs
/// 100-300 ms of latency for the whole re-probe window, so wait longer first and
/// re-probe the direct path much sooner.
pub fn lan() -> Self {
    Self {
        probe_schedule: [
            Duration::from_secs(3),
            Duration::from_secs(10),
            Duration::from_secs(30),
        ],
        required_consecutive_wins: 3,
        dual_send_overlap: Duration::from_millis(200),
        blackhole_rescue_after: Duration::from_millis(1_200),
        make_before_break_after: Duration::from_millis(3_000),
    }
}
```

```rust
// crates/qlink-net/src/migration.rs，impl PathMigrationController 内
/// Swaps the timing profile in place, e.g. once the route is known to be `LanDirect`.
/// Resets the probe cadence so the new schedule applies from the start.
pub fn set_config(&mut self, cfg: PathMigrationConfig) {
    self.cfg = cfg;
    self.probe_attempt = 0;
}
```

调用点（`crates/qlink-core/src/viewer.rs:689` 附近）：在 `RouteKind` 解析完成后

```rust
if route_is_lan {
    migration_ctrl.set_config(qlink_net::migration::PathMigrationConfig::lan());
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test -p qlink-net`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/qlink-net/src/migration.rs crates/qlink-core/src/viewer.rs
git commit -m "fix(net): LAN-specific blackhole tolerance and faster direct re-probe"
```

---

### Task 8: 清理死协议与死常量

**Files:**
- Modify: `crates/qlink-proto/src/control.rs:59-72`（`CaptureConfig`）
- Modify: `crates/qlink-proto/src/media.rs:11`（`MEDIA_AUDIO_OPUS`）

- [ ] **Step 1: 保留 `CaptureConfig` 但标注保留用途**

删除会让 `tag = "11"` 变成未使用编号；保留结构体并加注释，避免未来复用编号导致协议冲突：

```rust
/// Reserved. Every field of a capture reconfiguration currently travels as an
/// `Unspecified` `HostCommand` with a `quality:` argument; this typed message was never
/// wired up. Keep the tag allocated so a future typed migration cannot collide.
#[derive(Clone, PartialEq, Message)]
pub struct CaptureConfig { /* unchanged */ }
```

- [ ] **Step 2: 标注 `MEDIA_AUDIO_OPUS` 为未实装**

```rust
// crates/qlink-proto/src/media.rs
/// Reserved: Opus was the original design but the shipped codec is IMA-ADPCM (`0x21`).
/// The decoder still accepts this tag and the Viewer logs-and-drops it, so an old peer
/// sending Opus produces a diagnosable warning instead of silence. Do not reuse the tag.
pub const MEDIA_AUDIO_OPUS: u8 = 0x20;
```

- [ ] **Step 3: 运行全量测试**

Run: `cargo test --workspace`
Expected: PASS

- [ ] **Step 4: 提交**

```bash
git add crates/qlink-proto/src/control.rs crates/qlink-proto/src/media.rs
git commit -m "chore(proto): document reserved CaptureConfig and MEDIA_AUDIO_OPUS"
```

---

## 验证计划（端到端）

1. **回归**：`cargo test --workspace` 必须全绿（现有 99+ 项）。
2. **IDR 预算**：`cargo test -p qlink-media --test idr_budget` 证明 300 KB IDR 在 12 Mbps 下扩散到 ≥150 ms。
3. **音频对抗**：`cargo test -p qlink-media --test audio_jitter_red_team` 证明乱序/丢包/大跳变都不产生反序或静音洞。
4. **真机弱网**：
   - 用 `clumsy` / `tc netem` 注入 8% 丢包 + 60 ms 抖动 + 30 ms 乱序，跑 30 分钟，观察：
     - `PacerStats.dropped_queue_overflow` 不再随 IDR 周期性飙升；
     - Viewer HUD 的 `fec_frames` 与 `dropped_frames` 比值稳定；
     - 音频主观无「撕扯」，`AudioJitterBuffer::depth_ms()` 稳定在 40~80 ms。
5. **LAN 稳定性**：在被控机 Wi-Fi 上手动触发一次信道扫描，确认会话不切中继（`RouteKind` 保持 `LanDirect`）。
6. **画质切换**：连续切换 5 档画质 + 5 档帧率，确认 `Applied live stream quality update` 中 `reconfig=false` 出现次数 ≤ 实际变化次数，且每次变化只产生 1 次 IDR。

## 明确不在本计划内（需独立计划）

- **音频编解码换成 Opus**（387 kbps → 96 kbps，并根治 ADPCM 的量化毛刺）。需要引入 `audiopus` 或平台 Opus，涉及三端 FFI 与 `Hello` 能力位协商，属于独立的协议演进。
- **音频 FEC**。在 Opus 落地前加 FEC 会把 387 kbps 推到 580 kbps，反而恶化低带宽表现 —— 顺序不能反。
- **重采样抗混叠滤波**（`qlink-win-codec/src/audio.rs:287-342`）。独立 DSP 任务。
- **u32 帧号回绕**（`fec.rs:421`）。需要 331 天连续会话才触发，优先级最低。
