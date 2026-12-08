# Qlink 资源所有权与控制权重构设计（v1 · 含红队复核）

> 目标：把"每会话一套采集/编码/音频/Pacer"改为"按显示器共享采集、按质量档共享编码、按订阅独立发送"，并把六个自适应器的决策权收口到一个控制器。
> 硬约束：**单 Viewer 路径的性能不得回退**；任何阶段可独立回滚；旧客户端必须继续可用。
> 本文所有结论都对应到现有代码位置，红队章节逐条攻击本设计。

---

## 0. 设计目标与非目标

### 目标

1. 编码成本与观看人数解耦：N 个 Viewer 不再产生 N 个编码器。
2. 慢 Viewer 不影响快 Viewer，更不影响采集线程。
3. 文件/终端/穿透不再击穿视频延迟预算。
4. 权限从"二元角色"升级为"能力矩阵"。
5. 所有决策有唯一归属，执行器只执行、只上报。

### 非目标

- 不重写 `qlink-proto` 线格式、`qlink-net` 身份/连通、E2EE。
- 不改移动端 UI 交互。
- 不在本次引入 AV1、HDR 新特性、云端转码。
- 不做跨机器分布式编码。

---

## 1. 不变量（Invariants）

任何阶段、任何开关组合下都必须成立：

| 编号 | 不变量 | 验证方式 |
|---|---|---|
| I1 | 每个显示器最多 1 个采集线程 | 运行时注册表断言 + 线程计数 |
| I2 | 同时活跃编码器 ≤ 预算（默认 2，全局 4） | 准入控制单测 |
| I3 | 慢订阅者不阻塞采集线程、编码线程或其他订阅者 | 注入 1 Mbps 慢订阅者压测 |
| I4 | 采集线程持 D3D11 context < 0.3 ms | 现有 `max_capture_copy_us` 指标 |
| I5 | 订阅者在首个 IDR 之前不接收任何 P 帧 | 依赖门控单测 |
| I6 | 最后订阅者离开后，rendition/capture 在 grace 内停止且无泄漏 | 8h soak + 句柄/VRAM 计数 |
| I7 | 角色降级在 1 帧内撤销能力并取消在途工具流 | 降级注入测试 |
| I8 | bulk 流量使交互 p95 上升 ≤ 10 ms，否则自动暂停 | 1 GB 传输 + 4K 视频并发 |
| I9 | 旧 Viewer ↔ 新 Host、新 Viewer ↔ 旧 Host 均可工作 | 4 组兼容矩阵 |
| I10 | 单 Viewer 端到端延迟不增加 > 2 ms | 改造前后 A/B |
| I11 | 单 Viewer GPU 编码占用不增加 > 5% | GPU 计时 A/B |
| I12 | rendition 重建导致的全屏黑屏 < 300 ms | 故障注入 |

---

## 2. 现状：资源所有权地图

### 2.1 每个 Viewer 连接实际拥有的资源

`serve_peer`（`qlink-host-win/src/main.rs:653`）每接受一个连接，就会创建：

| 资源 | 位置 | 数量 |
|---|---|---|
| 屏幕采集线程（DXGI/WGC/GDI） | `main.rs:1107` → `run_win_capture_encode_loop` | 1 / Viewer |
| VRAM 编码 worker + 编码器 | `main.rs:2609` `VramEncodeWorker::spawn` | 1 / Viewer |
| 视频发送任务（Tokio） | `main.rs:1221` `video_tx_task` | 1 / Viewer |
| MicroPacer OS 线程 | `qlink-core/src/host.rs:1176/1599` | 1–2 / Viewer |
| WASAPI 桌面音频采集线程 | `main.rs:1169` `run_win_audio_loop` | 1 / Viewer |
| 输入注入 worker | `main.rs:936` `InputWorkerHandle::spawn` | 1 / Viewer |
| 工具分发任务 | `main.rs:1012` | 1 / Viewer |
| 麦克风接收线程（可选） | `main.rs:926` | 1 / Viewer |

**结论**：4 个 Viewer ≈ 20+ 个 OS 线程、4 个编码器、4 次 4K 采集。这就是"多 Viewer 不可用"的根因。

### 2.2 现有并发模型

```
[采集线程] --CopyResource--> [VramInputRing 4 槽]
                                   │ Condvar, 单消费者
                                   ▼
                          [VramEncodeWorker 线程]
                                   │ mpsc video_q
                                   ▼
                          [video_tx_task (Tokio)]
                                   │
                                   ▼
                     [HostVideoSender] --Arc<MicroPacer>--> [Pacer OS 线程] --> QUIC
```

关键事实：

- `VramInputRing` 是**单消费者**模型：槽位状态 `InUseByEncoder`，`ConsumedVramSlot` 在 Drop 时释放（`vram_ring.rs:27/396`）。
- `MicroPacer` 是**每会话**一个 OS 线程（`pacer.rs:189`）。
- 每个会话有自己的 `Governor`、`fec_ratio`、`last_idr_state`（`host.rs:82-88`）。

### 2.3 现有控制权分布（六个控制器）

| 控制器 | 位置 | 控制量 | 时间尺度 |
|---|---|---|---|
| Governor | `qlink-media/governor.rs` | 码率、帧率阶梯、FEC 比例 | 0.8–60 s |
| backlog gate | `host.rs:105-150` | 整帧丢弃 | 每帧 |
| MicroPacer | `pacer.rs` | 发包速率、NACK 抢占 | 1–12 ms |
| IDR limiter | `host.rs` / `main.rs` | 关键帧频率 | 200–600 ms |
| Path migration | `qlink-net/migration.rs` | Relay/P2P | 10–60 s |
| Reconnect | `viewer.rs` | 会话重建 | 秒级 |

它们各自正确，但没有"谁最终负责"。

---

## 3. 目标所有权模型

### 3.1 对象图

```
Process
├── SessionRegistry                 # 会话、角色、能力、审计（唯一授权者）
├── LinkCoordinator                 # 交互 vs bulk 的带宽分配（唯一配额者）
├── CaptureRegistry                 # key = display_index
│    └── DisplayCapture             # 1 采集线程 + VramInputRing + 光标 + 隐私屏
│         ├── Rendition(High)       # 1 编码器 + 1 编码线程 + EncodeSQC
│         │    ├── Subscription(A)  # 1 Pacer 线程 + RetransmitRing + NetSQC
│         │    └── Subscription(B)
│         └── Rendition(Low)
│              └── Subscription(C)
├── AudioRegistry
│    ├── DesktopAudioCapture        # 1 次 WASAPI Loopback
│    │    ├── OpusRendition         # 1 Opus 编码器（共享）
│    │    └── AdpcmRendition        # 1 ADPCM 编码器（回退）
│    └── MicMixer                   # 每会话输入，单路混音输出
└── ToolDispatcher                  # 每会话，按能力门控
```

### 3.2 所有权规则

| 对象 | 拥有 | 引用计数 | 销毁条件 |
|---|---|---|---|
| `DisplayCapture` | 采集线程、ring、光标合成 | 被 Rendition 引用 | 无 Rendition 且超过 10 s grace |
| `Rendition` | 编码器、编码线程、EncodeSQC | 被 Subscription 引用 | 无 Subscription 且超过 5 s grace |
| `Subscription` | Pacer 线程、重传环、NetSQC | 被 Session 引用 | 会话关闭或切档 |
| `SessionRegistry` | 能力、审计、角色 epoch | 进程级 | 进程退出 |
| `LinkCoordinator` | bulk 配额 | 进程级 | 进程退出 |

### 3.3 关键决策：谁直接消费 VRAM 环

`VramInputRing` 是单消费者。两个 rendition 不能同时 `acquire` 同一个槽位。三种方案：

| 方案 | 做法 | 评价 |
|---|---|---|
| A. 环形多消费者 | 槽位引用计数，所有消费者释放后回收 | 改热路径，慢消费者会卡住整环，**否决** |
| B. 所有 rendition 都拷贝 | 每个 rendition 先 `CopyResource` 再编码 | 单 Viewer 也付拷贝成本，**否决** |
| C. 直接消费者 + 次级拷贝 | 首个 rendition 零拷贝直读；后续 rendition 拷贝一帧后释放 | 单 Viewer 路径零变化，**采用** |

规则：

- **首个活跃 rendition 标记 `direct_consumer`**，走现有零拷贝路径。
- 其余 rendition 在 `acquire` 后立刻 `CopyResource` 到自己的 BGRA 纹理，然后释放槽位；缩放/转 NV12 在各自纹理上做。
- 若 `direct_consumer` 销毁，不迁移已有消费者；下一个新建的 rendition 成为 direct。避免运行中切换所有权。

### 3.4 关键决策：编码后如何扇出

```rust
pub struct EncodedFrame {
    pub frame_id: u32,
    pub keyframe: bool,
    pub meta: FrameMeta,
    pub shards: Arc<[Bytes]>,   // 只读，多订阅共享
    pub wire_bytes: usize,
    pub encoded_at: Instant,
}
```

- `Rendition` 编码一次，生成 `Arc<EncodedFrame>`。
- 每个 `Subscription` 克隆 Arc，交给自己的 `MicroPacer`。
- 重传环按订阅独立保存（每订阅最多 4 MiB），只存 Arc 引用，不复制分片数据。
- 订阅丢帧只影响自己，不影响 `EncodedFrame` 的生存期。

### 3.5 关键决策：编码器的背压依据

编码线程不能看"最慢订阅者"，否则一个慢 Viewer 会拖死所有人。规则：

```
编码线程每帧检查：
  primary = controller 的订阅（若无 controller，取最早加入的订阅）
  if primary.backlog > primary.limit: 跳过该帧（并请求 IDR）
  其他订阅：各自 pacer 丢弃，不反馈到编码线程
```

- 编码帧率由内容 + `EncodeSQC` 决定，不被慢订阅者拉低。
- 慢订阅者如果长期拥塞，`NetSQC` 把它切到 Low rendition，而不是拖慢 High。

---

## 4. 控制权模型

### 4.1 三层时间尺度

| 层 | 时间尺度 | 决策者 | 执行器 | 允许改的变量 |
|---|---|---|---|---|
| 快环 | 1–100 ms | `NetSQC` | `MicroPacer`、FEC、NACK | 发包节奏、校验比例、补片 |
| 中环 | 0.2–3 s | `NetSQC` / `EncodeSQC` | 切档、丢帧、编码器重配 | 订阅档位、fps 上限、码率、QP |
| 慢环 | 5–60 s | `EncodeSQC` / `PathController` | 编码器重建、路径迁移 | 分辨率、编码器、Relay/P2P |
| 事件 | 即时 | `SessionRegistry` | 工具门控 | 能力授予/撤销 |

### 4.2 决策权矩阵

| 变量 | 唯一决策者 | 其他模块的角色 |
|---|---|---|
| 编码器类型/分辨率/QP | `EncodeSQC`（每 rendition） | 只上报测量 |
| rendition 目标码率 | `EncodeSQC` | 编码器只执行 |
| 订阅 High/Low | `NetSQC`（每 subscription） | 只上报 RTT/丢包/队列 |
| 每订阅 fps 上限 | `NetSQC` | pacer 丢帧 |
| FEC 比例 | `NetSQC` | FEC 编码器执行 |
| 发包速率 | `NetSQC` | pacer 执行 |
| bulk 配额 | `LinkCoordinator` | bulk pacer 执行 |
| 路径 | `PathController` | migration 执行 |
| 能力 | `SessionRegistry` | 工具门控执行 |

**铁律**：一个变量只有一个决策者。执行器不得"顺手"改工作点。

### 4.3 冲突消解

| 冲突 | 规则 |
|---|---|
| EncodeSQC 想 4K，唯一订阅者链路撑不住 | NetSQC 切 Low；High 无订阅者，5 s 后销毁 |
| 两个订阅者档位诉求不同 | Controller 的订阅决定 High；其余只能 Low |
| bulk 想要更多带宽，交互 p95 超预算 | LinkCoordinator 暂停 bulk 200 ms，再按 80% 配额恢复 |
| 编码器重建与推流同时发生 | make-before-break：新编码器就绪并产出 IDR 后再切，旧编码器延后 500 ms 销毁 |
| 角色降级与上传同时发生 | epoch 自增 + 原子撤销；上传每块检查 `can_upload()` |

---

## 5. 并发与一致性设计

### 5.1 线程模型（目标）

| 线程 | 数量 | 职责 |
|---|---|---|
| Capture | 1 / 显示器 | 只做 `Acquire + CopyResource`，绝不阻塞 |
| Encode | 1 / rendition | 转换 + 编码 + 发布 `EncodedFrame` |
| Pacer | 1 / subscription | 按订阅速率发包、NACK 抢占 |
| Audio capture | 1 / 进程 | WASAPI Loopback |
| Audio encode | 1 / 格式 | Opus / ADPCM |
| Input | 1 / controller | SendInput |

4 个 Viewer、2 个 rendition 时：2 采集 + 2 编码 + 4 Pacer + 1 音频 = 9 个线程，远低于现在的 20+。

### 5.2 锁顺序

```
SessionRegistry → CaptureRegistry → Rendition → Subscription
```

- 任何路径不得反向加锁。
- 不得持锁 `await`。
- 采集线程只碰 ring 的锁；不碰 Subscription 锁。
- 编码线程只碰 Rendition 与 ring；发布用 `try_send`，不阻塞。

### 5.3 关停顺序

```
停止新订阅 → 停止 Pacer → 停止 Encode → 停止 Capture → 释放 GPU 资源
```

- `Drop` 顺序由所有权保证：Subscription 先于 Rendition，Rendition 先于 DisplayCapture。
- 每个对象带 `shutdown` 标志与 `Condvar` 唤醒，避免线程睡死。

### 5.4 IDR 协调

- 每个 rendition 一个 `IdrCoordinator`：合并 200 ms 内的所有请求，最多 1 次/200 ms。
- 新订阅者加入：置 `needs_idr`，在收到 IDR 前丢弃所有 P 帧。
- rendition 重建：新编码器首帧强制 IDR，旧编码器继续服务到新 IDR 产出。

### 5.5 音频所有权

- 桌面音频：1 次采集，按格式分 2 个 rendition（Opus / ADPCM），订阅者按 `Hello.supports_opus_audio` 订阅。
- 麦克风：每个 Viewer 自己的流，无法共享采集；在 Host 侧混音后输出。
- 音频编码器数量上限 2（Opus + ADPCM），与视频预算分开计。

---

## 6. 双连接与流量分级

### 6.1 为什么必须双连接

单 QUIC 连接只有一个 BBR 拥塞窗口。文件传输把窗口填满后，视频 datagram 只能排队。应用层优先级只能"少发"，不能"隔离排队"。第一原理解法是**两个拥塞域**。

### 6.2 设计

- 新增 ALPN `qlink-bulk/1`。
- Viewer 在交互连接建立后，用同一 Ed25519 身份、同一 mux socket 发起第二条连接。
- 握手后发送 `BindBulk { session_id, ts, signature }`；Host 校验签名与活跃会话，绑定到同一 `SessionRegistry` 条目。
- 工具流（`0x01/0x02/0x03`）只允许走 bulk 连接；交互连接拒绝工具流。
- 旧客户端不提供 `qlink-bulk/1` → Host 回退到单连接模式（工具仍在交互连接上），并标记 `legacy_single_conn`。

### 6.3 LinkCoordinator

```
estimate = 交互连接的带宽估计（BBR delivery rate + RTT/丢包修正）
interactive_demand = 视频码率 + 音频码率 + 控制/输入开销
bulk_quota = max(0, estimate - interactive_demand) × 0.8
if interactive_p95 > L_budget: bulk_quota = 0 for 200ms
```

- 配额 1–5 s 更新一次，带 20% 迟滞，避免抖动。
- Relay 模式下默认 `bulk_quota = min(quota, 2 Mbps)`，防止中转带宽翻倍。
- 移动端第一阶段不启用 bulk 连接，保持单连接。

---

## 7. 能力矩阵

### 7.1 数据结构

```rust
bitflags! {
    pub struct Capability: u32 {
        const VIEW = 1 << 0;
        const CONTROL = 1 << 1;
        const CLIPBOARD = 1 << 2;
        const FILE_DOWNLOAD = 1 << 3;
        const FILE_UPLOAD = 1 << 4;
        const TERMINAL = 1 << 5;
        const PORT_FORWARD = 1 << 6;
        const GAMEPAD = 1 << 7;
        const MIC = 1 << 8;
        const PRIVACY = 1 << 9;
    }
}

pub struct SessionGrant {
    pub capabilities: Capability,
    pub epoch: u64,
}
```

### 7.2 预设

| 预设 | 能力 |
|---|---|
| ViewOnly | VIEW |
| FileOnly | VIEW + FILE_DOWNLOAD + FILE_UPLOAD |
| Support | VIEW + CONTROL + CLIPBOARD + FILE_* + PRIVACY |
| Full | 全部 |

### 7.3 执行点

- 工具分发器：`TERMINAL` / `PORT_FORWARD` / `FILE_*` 各自检查。
- 输入注入：`CONTROL`。
- 剪贴板：`CLIPBOARD`（双向）。
- 手柄/麦克风：`GAMEPAD` / `MIC`。
- 隐私屏：`PRIVACY`。
- 每次拒绝写审计事件（谁、何时、哪个能力、哪个操作）。

### 7.4 兼容

- 旧客户端不发送能力协商 → 默认 `Full`（与现状一致）。
- 新客户端可请求预设；Host 可拒绝并降级。

---

## 8. 迁移路线（Strangler，每阶段可回滚）

| 阶段 | 内容 | 周期 | 开关 | 回滚 |
|---|---|---|---|---|
| S0 | 接口抽取 + 指标埋点，不改行为 | 1–2 周 | 无 | 直接回退 |
| S1 | 能力矩阵（独立） | 1–2 周 | `capability_matrix` | 默认 Full |
| S2 | 采集共享（每显示器 1 采集，仍每会话编码） | 2–3 周 | `shared_capture` | 旧路径保留 |
| S3 | 编码共享（High/Low + 订阅扇出） | 3–4 周 | `shared_encode` | 旧路径保留 |
| S4 | 双连接 + LinkCoordinator | 3–4 周 | `dual_conn` | 单连接回退 |
| S5 | SQC 收口，移除每会话 Governor | 3–5 周 | `sqc_v2` | 保留旧 Governor |

**总计 13–20 人周**，与上一轮估算一致。

### 8.1 每个阶段的"不降反升"闸门

| 阶段 | 必须证明 |
|---|---|
| S0 | 新旧路径输出逐帧哈希一致、延迟差 < 0.5 ms |
| S1 | 旧客户端行为不变；拒绝事件可审计 |
| S2 | 2 Viewer 时采集线程 = 1；单 Viewer 延迟不变 |
| S3 | 2 Viewer 时 GPU 编码 ≤ 1.3× 单 Viewer；慢 Viewer 不影响快 Viewer |
| S4 | 1 GB 传输 + 4K 视频，交互 p95 上升 ≤ 10 ms |
| S5 | 8h soak 无振荡；码率切换次数 ≤ 旧版 1.2× |

### 8.2 灰度

- 按设备 ID 哈希 5% → 20% → 50% → 100%。
- 每阶段保留旧路径至少一个版本。
- 关键指标异常自动熔断回旧路径（feature flag 服务端可控）。

---

## 9. 验证计划

### 9.1 不变量测试

- 注册表引用计数：创建/销毁 10,000 次，线程与句柄零增长。
- 编码器预算：并发请求 8 个 rendition，最多 2 个成功，其余排队或降级。
- 慢订阅者：注入 1 Mbps 订阅者，Controller 的 p95 延迟上升 < 2 ms。
- 降级：Controller → Viewer 后 1 帧内无法上传/开终端。

### 9.2 性能基线与非回归门槛

| 指标 | 基线 | 门槛 |
|---|---|---|
| 单 Viewer LAN 1080p60 玻璃到玻璃 p95 | 改造前实测 | ≤ +2 ms |
| 单 Viewer GPU 编码占用 | 改造前实测 | ≤ +5% |
| 采集线程持锁时间 | < 300 µs | ≤ 300 µs |
| 2 Viewer 编码占用 | 2.0× | ≤ 1.3× |
| 4 Viewer 线程数 | ~20+ | ≤ 12 |
| 1 GB 传输时视频 p95 | — | ≤ +10 ms |

### 9.3 混沌测试

- 编码器创建失败 / 运行中崩溃。
- 显示器拔插、分辨率切换、HDR 开关。
- 隐私屏开关、锁屏、UAC Secure Desktop。
- 网络切换（Wi-Fi → 5G）、Relay ↔ P2P。
- 订阅者加入/离开风暴（1 秒 10 次）。
- 进程被杀（Job Object 清理）。

### 9.4 兼容矩阵

| Host | Viewer | 期望 |
|---|---|---|
| 新 | 旧 | 单连接、单编码、Full 能力 |
| 旧 | 新 | 旧行为；新端自动降级 |
| 新 | 新 | 全部新特性 |

---

## 10. 红队复核：20 个失败模式

| # | 失败模式 | 后果 | 设计对策 | 验证 |
|---|---|---|---|---|
| 1 | 慢订阅者阻塞编码线程 | 所有人卡 | 编码只看 primary；其他订阅 try_send 丢弃 | 注入慢订阅者 |
| 2 | 两个 rendition 争抢 ring 槽 | 死锁/花屏 | direct + copy 规则，环仍单消费者 | 并发压测 |
| 3 | 编码器预算耗尽 | 新 Viewer 黑屏 | 准入控制 + 复用现有 rendition | 8 并发订阅 |
| 4 | Controller 切 Low 导致 High 销毁，恢复时抖动 | 反复重建 | 30 s keep-warm + 20% 迟滞 | 弱网振荡测试 |
| 5 | 新订阅者引发 IDR 风暴 | 带宽尖峰 | 200 ms 合并 + 单次 IDR | 10 次/秒加入 |
| 6 | 切屏时旧采集先停 | 黑屏 | make-before-break：新采集就绪再停旧 | 切屏 100 次 |
| 7 | 隐私屏开关触发采集重启 | 黑屏/漏画面 | 隐私层与采集解耦，只改 overlay | 开关 50 次 |
| 8 | 编码器崩溃影响所有订阅 | 全黑 | 看门狗 + 重建 + 软编回退 + IDR | 注入崩溃 |
| 9 | bulk 连接绕过会话鉴权 | 越权 | `BindBulk` 签名 + 会话绑定 + epoch | 伪造绑定 |
| 10 | 两条 BBR 互相抢带宽 | 交互延迟飙升 | LinkCoordinator 配额 + 暂停 | 1 GB 并发 |
| 11 | Relay 下 bulk 翻倍占带宽 | 中转成本/限速 | Relay 默认 bulk ≤ 2 Mbps | Relay 压测 |
| 12 | 每订阅 Pacer 线程过多 | 线程膨胀 | 上限 4 Viewer；后续可换时间轮 | 4 Viewer |
| 13 | Arc 分片导致内存滞留 | OOM | 每订阅重传环 4 MiB 上限 | 8h soak |
| 14 | 降级与上传竞态 | 越权写入 | epoch + 每块检查 + 原子撤销 | 竞态注入 |
| 15 | 旧客户端不认新 ALPN | 连接失败 | 双 ALPN 回退 + 默认 Full | 兼容矩阵 |
| 16 | 音频格式不一致 | 无声 | 按格式分 rendition + ADPCM 回退 | 旧端连接 |
| 17 | 切档后时间戳断裂 | 花屏/卡顿 | 新订阅从 IDR 起，时间戳连续 | 切档 100 次 |
| 18 | 次级 rendition 拷贝开销 | 帧率下降 | 仅第二路存在时拷贝；实测 < 0.3 ms | GPU 计时 |
| 19 | 进程退出未释放编码器 | GPU 泄漏 | RAII + 固定关停顺序 + Job Object | 100 次启停 |
| 20 | 开关组合爆炸 | 未测路径 | 限制 3 个主开关，矩阵覆盖 8 组 | CI 矩阵 |

---

## 11. 风险登记表

| 风险 | 概率 | 影响 | 缓解 | 触发回滚的信号 |
|---|---|---|---|---|
| 共享编码导致画质被"最慢者"拖累 | 中 | 高 | primary 决定编码；慢者切 Low | 慢订阅者存在时 primary p95 上升 > 2 ms |
| 双连接在某类 NAT 下失败 | 中 | 中 | 回退单连接 | bulk 建链失败率 > 5% |
| LinkCoordinator 振荡 | 中 | 中 | 1–5 s 时间常数 + 迟滞 | bulk 配额 1 分钟内变化 > 10 次 |
| 编码器预算过低 | 低 | 中 | 可配置；按 GPU 探测 | 订阅被拒率 > 1% |
| 能力矩阵破坏旧客户端 | 低 | 高 | 默认 Full + 兼容矩阵 | 旧端连接失败率 > 0.5% |
| 采集共享引入画面错位 | 低 | 高 | 每显示器独立 capture key | 帧哈希不一致 |

---

## 12. 开放决策（需要产品/架构拍板）

1. **最大 Viewer 数**：建议 4；超出排队还是拒绝？
2. **rendition 阶梯**：High = 原生/bpp 目标；Low = 720p30 / 1.5 Mbps。是否要第三档 1080p？
3. **Controller 是否允许主动选 Low**：允许，但 UI 提示"当前为流畅档"。
4. **移动端是否启用 bulk 连接**：建议第二阶段，先桌面。
5. **Relay 下 bulk 策略**：默认 2 Mbps 上限，还是完全禁用？
6. **能力矩阵 UI**：只暴露 4 个预设，还是允许逐项开关？
7. **旧 Governor 保留多久**：建议 2 个版本，之后删除。

---

## 13. 代码落点

| 改造 | 文件 |
|---|---|
| 会话资源所有权 | `qlink-host-win/src/main.rs:653 serve_peer` |
| 采集注册表 | 新增 `qlink-host-win/src/capture_registry.rs` |
| rendition/订阅 | 新增 `qlink-media/src/rendition.rs`、`subscription.rs` |
| 编码扇出 | `qlink-core/src/host.rs:190 HostVideoSender` |
| Pacer 每订阅 | `qlink-media/src/pacer.rs:189` |
| 音频共享 | `qlink-host-win/src/main.rs:1169`、`qlink-win-codec/src/audio.rs` |
| 双连接 | `qlink-net/src/identity.rs`（ALPN）、`qlink-core/src/host.rs`（BindBulk） |
| 配额 | 新增 `qlink-media/src/link_coordinator.rs` |
| 能力矩阵 | `qlink-tools/src/lib.rs:38`、`session_hub.rs` |
| 指标 | 新增 `qlink-media/src/metrics.rs` |

---

## 14. 最终判断

这次重构的难点不在"共享"，而在**共享之后谁负责**：

- 共享采集 → 谁负责显示器生命周期？
- 共享编码 → 谁负责画质与码率？
- 共享连接 → 谁负责带宽分配？
- 共享权限 → 谁负责授权与审计？

本文的答案是四个唯一所有者：`CaptureRegistry`、`EncodeSQC`、`LinkCoordinator`、`SessionRegistry`。只要这四个边界不被打破，重构就不会"不降反升"；一旦有人绕过它们"顺手改一下"，系统就会回到今天六个控制器互相打架的状态。

---

*本文与 `docs/Qlink_第一原理优化路线.md`、`docs/Qlink_功能漏洞与对齐路线.md` 共享 Layer 0，应合并排期。*
