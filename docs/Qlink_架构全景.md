# Qlink 轻连 — 底层架构与功能架构全景

> 基于工作区当前代码实测整理（版本 `1.1.10`，`main` 分支 + 未提交改动）。
> 本文以**代码事实**为准，不照抄 README；文档与实现不一致处单列在第 14 章。

---

## 0. 一句话结论

Qlink 不是"一个远控 App"，而是**一套自研的实时传输栈 + 三端原生渲染壳**：

- 传输层自己实现了「单 UDP Socket 四协议复用 + 四级连通竞速 + 隧道级路径热迁移」；
- 媒体层自己实现了「RS-FEC 分片 + MicroPacer + Governor 拥塞控制 + 混合 NACK」；
- 会话层把 QUIC 当成一条可无限开子流的隧道，把远控、文件、终端、端口映射、剪贴板全部塞进同一条 E2EE 连接；
- 服务端只做信令、账号、STUN 与兜底中转，**结构上无法解密任何业务数据**。

---

## 1. 仓库规模实测

| 层 | 目录 | 语言 | 规模 |
|---|---|---|---|
| 协议 | `crates/qlink-proto` | Rust | 5 文件 / 1,564 行 |
| 网络 | `crates/qlink-net` | Rust | 12 文件 / 6,825 行 |
| 媒体 | `crates/qlink-media` | Rust | 12 文件 / 4,841 行 |
| 会话核心 | `crates/qlink-core` | Rust | 7 文件 / 5,972 行 |
| Windows 编解码 | `crates/qlink-win-codec` | Rust | 13 文件 / 10,709 行 |
| Windows 被控端 | `crates/qlink-host-win` | Rust | 10 文件 / 10,576 行 |
| Windows 控制端 | `crates/qlink-viewer-win` | Rust | 4 文件 / 10,236 行 |
| 效率套件 | `crates/qlink-tools` | Rust | 7 文件 / 3,348 行 |
| 高级能力 | `crates/qlink-advanced` | Rust | 8 文件 / 2,055 行 |
| 服务端 | `crates/qlink-hub` | Rust | 8 文件 / 7,050 行 |
| 移动端 FFI | `crates/qlink-mobile-ffi` | Rust | 4 文件 / 3,566 行 |
| **Rust 合计** | | | **90 文件 / 66,742 行** |
| 桌面主控台 | `apps/desktop` | TS/React | 13 文件 / 11,876 行 |
| 桌面 Tauri 后端 | `apps/desktop/src-tauri` | Rust | 3,509 行 / 46 个注册命令 |
| Android | `mobile/android` | Kotlin | 17,517 行 |
| iOS | `mobile/ios` | Swift | 16,706 行 |
| Cloudflare Hub | `deploy/cf-hub` | TypeScript | 3,266 行 |
| 测试 | `crates/**/tests` + 单测 | Rust | 216 个 `#[test]` / `#[tokio::test]` |

产物（`dist-release/`）：`Qlink_1.1.10_x64-setup.exe`（16.6 MB）、`Qlink_1.1.10_x64-portable.zip`、`Qlink-Android-1.1.10.apk`（31.3 MB）、`Qlink-iOS-1.1.10.ipa`（7.7 MB）。

---

## 2. 进程与部署拓扑

### 2.1 Windows 桌面端（一个安装包 = 4 个可执行体）

```
Qlink.exe (Tauri v2 主控台)
├── qlink-hub.exe        本地信令 + 内置 STUN + UDP 中转（可一键启停）
├── qlink-host-win.exe   被控端守护进程（--ipc-stdin 与主控台 JSON 行 IPC）
├── qlink-viewer-win.exe 独立远控渲染窗口（每个会话一个进程）
└── 文件传输 worker      复用 tools-only ALPN 的短连接进程
```

- 主进程通过 **Win32 Job Object** 托管全部子进程，`RunEvent::Exit` 时统一 `kill`，杜绝孤儿进程。
- 子进程启动前全部走白名单校验：`validate_ws_url` / `validate_device_id` / `validate_assist_code` / `validate_forward_spec` / `validate_mac_spec`（`lib.rs` 内 12 项红队单测覆盖命令注入、参数注入、路径穿越）。
- 主控台与远控窗口分离：主控台是 920×680 固定尺寸无边框窗口；远控窗口是独立的纯 Rust Win32/D3D11 窗口，不经过 WebView，保证 144Hz 呈现不被浏览器合成器拖慢。

### 2.2 移动端

Android / iOS 都是**纯原生 UI + 共享 Rust 静态库**：

```
Kotlin (Compose)  ─┐
                   ├─ JNI/C-ABI ─ libqlink_mobile_ffi.so / QlinkCore.xcframework
Swift (SwiftUI)   ─┘                 └─ qlink-core → qlink-net/media/tools
```

`qlink-mobile-ffi` 导出 32 个 `#[no_mangle] extern "C"` 函数：连接、鼠标绝对/相对、按键、文本、手柄、IDR、HostCommand、批注、文件列表/上传/下载、剪贴板、麦克风 PCM、PTY open/write/resize/close、端口映射 start/stop、断开/销毁。内部自持多线程 Tokio runtime，UI 线程永不阻塞。

### 2.3 服务端三种形态

| 形态 | 入口 | 组成 |
|---|---|---|
| 单二进制 | `qlink-hub` | WSS 信令 `:9000` + STUN `:3478` + UDP 中转 `:3479`（默认限速 25 Mbps） |
| Docker | `deploy/docker-compose.yml` + Caddy/Nginx | 同上，反代终止 TLS |
| 无服务器 | `deploy/cf-hub` | Cloudflare Workers + Durable Objects，实现同一套信令/账号/OTP/WS 中转 |

---

## 3. 五层架构

```
L4 交互层    Tauri/React 主控台 · Win32/D2D 远控窗口 · Compose · SwiftUI
L3 能力层    qlink-tools（文件/终端/端口映射/剪贴板） · qlink-advanced（手柄/隐私屏/WoL/协助码/锁屏）
L2 媒体层    qlink-media（FEC/Governor/Pacer/Jitter/Telemetry） · qlink-win-codec（DXGI/WGC/MF/NVENC/WASAPI）
L1 会话层    qlink-core（HostAgent / ViewerSession / 对称收敛 / 多流编排）
L0 传输层    qlink-net（Ed25519 身份 / 四协议复用 / STUN / UPnP / 打洞 / 热迁移 / LAN 发现）
L-1 线格式   qlink-proto（Protobuf 控制+信令 / 定长二进制媒体头）
```

依赖方向严格单向：`core → net/media/tools/advanced → proto`，`win-codec` 只被 `host-win`/`viewer-win` 使用，移动端不依赖任何 Windows 代码。

---

## 4. 建链全流程（Host 侧视角）

1. **注册**：Host 生成 `REGISTER:{device_id}:{ts}` 的 Ed25519 签名，经 WSS 发 `RegisterHost`；Hub 校验 `derive_device_id(pubkey) == device_id` 且时间戳在窗口内，回 `RegisterAck`（含 STUN 地址）。
2. **候选收集**（`gather_candidates_with_report`，与连接请求并行）：
   - 物理网卡 LAN IPv4/IPv6（严格过滤 Wintun/Clash/WireGuard/Tailscale/ZeroTier/WSL/Hyper-V/VMware/Docker，`198.18.0.0/15` Fake-IP 与 `fc00::/7` ULA 直接丢弃）；
   - 公网 IPv6；
   - UPnP IGD 映射（650 ms 预算）；
   - 多 STUN 并发探测（950 ms 预算，8 个国内外 STUN，含直连 IP 绕过 Fake-IP DNS）；
   - 可选 overlay 网卡（`QLINK_ALLOW_OVERLAY_NICS`，优先级 550）。
3. **NAT 分类**：比较不同 STUN 服务器观测到的映射地址 → `OpenInternet / Cone / Symmetric{stride} / UdpBlocked / Unknown`。
4. **Hub 转发**：`ConnectRequest` 经 Hub 做自控拦截、`device_allows_control`、**1:1 控制租约**、双向防链式（A→B 时禁止 B→C 与 C→A），盖章 `same_account`，签发 16 字节中转 token，转发给 Host。
5. **对称收敛**：Host 立刻绑定 mux socket、预武装 WS 中转、回 `ConnectResponse`（含自身候选与公钥），**同时**开始监听 QUIC 与应答 Probe——避免双端路径分裂。
6. **打洞竞速**（`race_free_first_with_policy`）：
   - 26 字节 `0x02` Probe（BLAKE3 keyed MAC 鉴权）按候选优先级并发；
   - 对称 NAT 额外开最多 96 个辅助 socket，每 65 ms 发 20 个预测端口 + 24 个随机端口，总随机端口上限 1200，进程级并发上限 2（防反射放大）；
   - 直连超时默认 3.2 s（有中转兜底）/ 8 s（无兜底）。
7. **QUIC 握手**：双方 TLS 1.3 证书里**直接嵌入永久 Ed25519 公钥**，`PinnedEd25519Verifier` 做双向 pinning；ALPN 协商 `qlink/1` 或 `qlink-file/1`（tools-only 会话）。
8. **会话建立**：Bi-Stream 0 上跑 4 字节长度前缀 + Protobuf `ControlMessage`（Hello / CaptureConfig / Input / Telemetry / IDR / Clipboard / Auth / HostCommand）。
9. **后台升迁**：Relay 建链后按 `10s → 30s → 60s` 探测 P2P，连续 3 次签名 Probe 成功 → 双发 200 ms 重叠后原子切直连，并重置 Governor 基线；直连静默 > 400 ms 单边回切中转，> 3 s 触发 make-before-break 重建。

### 4.1 QUIC 传输参数（`qlink-net/src/identity.rs`）

| 参数 | 值 | 原因 |
|---|---|---|
| 拥塞控制 | **BBR** | 随机丢包不塌窗，交给 RS-FEC 处理 |
| 初始窗口 | 96 KB | 首帧 IDR + FEC 突发不炸家用路由器 |
| idle timeout | 30 s | 抗 CGNAT / Wi-Fi 漫游 |
| keepalive | 2.5 s | 防半开 |
| initial RTT | 45 ms | 防跨网 PTO 重传风暴 |
| MTU | 1200（默认）/ 1410（LAN DF-PMTU 验证通过） | 减少 20% 分片数 |
| Datagram 缓冲 | 发送 2 MB / 接收 4 MB | 与 backlog 上限配合 |
| DPLPMTUD | 关闭 | 避免中途 MTU 抖动 |

---

## 5. 线格式总表

### 5.1 单 UDP Socket 首字节多路复用（`qlink-net/src/mux.rs`）

利用 RFC 9000 的 Fixed Bit（`0x40`）恒为 1，首字节高两位为 `00` 的报文与 QUIC 数学正交：

| 首字节 | 协议 | 结构 |
|---|---|---|
| `0x00/0x01` + `0x2112A442` | STUN | RFC 5389 Binding Request/Response |
| `0x02` | P2P Probe | `kind(1) + nonce(8) + blake3_mac(16)` = 26 B |
| `0x03` | Relay Envelope | `session_token(16) + quic_payload`，仅 17 B 开销 |
| `0x04` | PMTU | `REQ/ACK + nonce + recv_len` |
| 其他 `(b0 & 0x40) != 0` | QUIC v1 | 直接交给 quinn |

### 5.2 媒体 Datagram（`qlink-proto/src/media.rs`）

| Tag | 用途 | 长度 |
|---|---|---|
| `0x10` | 视频 FEC 分片 v1 | 22 B 头 |
| `0x11` | 视频 FEC 分片 v2（+10 µs 分段遥测 + 扩展 flags） | 28 B 头 |
| `0x20` | Opus 音频（48 kHz 立体声，约 96 kbps） | 9 B 头 + ≤640 B |
| `0x21` | IMA-ADPCM 桌面音频 | 9 B 头 + 968 B |
| `0x22` | IMA-ADPCM 反向麦克风 | 同上 |
| `0x23` | 0-RTT 绝对鼠标 | 13 B |
| `0x24` | 选择性分片 NACK（48 bit 位图） | 14 B |
| `0x25` | 0-RTT 相对鼠标（RawInput） | 13 B |
| `0x26` | 0-RTT 亚格滚轮 | 9 B |
| `0x27` | 0-RTT 离散键/鼠标键伴随包 | 14 B |
| `0x28` | Opus 音频 XOR-FEC（4 包一组） | 7 B FEC 头 |

视频头 flags：`bit0 keyframe`、`bit1 new_frame`、`bit2 BT.709 Full`、`bit3 4:4:4`、`bit4 intra-refresh`、`bit5 光标已省略`。

### 5.3 QUIC 流分层

| 流 | Tag | 业务 |
|---|---|---|
| Bi-Stream 0 | — | 控制流（长度前缀 + Protobuf） |
| Bi-Stream 1+ | `0x01` | TCP 端口映射 / 内网穿透 |
| Bi-Stream 1+ | `0x02` | 持久化 ConPTY 终端 |
| Bi-Stream 1+ | `0x03` | 断点续传文件 / 目录浏览 |
| Bi-Stream 1+ | `0x04` | 高优先级输入流 v2（0-RTT 伴随包的可靠副本） |
| Bi-Stream 1+ | `0x05` | 高优先级有序音频流 v2 |

### 5.4 Protobuf 控制消息

`Hello`（版本/平台/编解码能力/Opus 能力/444 能力）· `CaptureConfig`（codec/chroma/fps/bitrate/width/height/display）· `InputEvent`（Key/MouseAbs/MouseRel/Button/Wheel/Text/Gamepad）· `GamepadRumble` · `CursorShape` · `TelemetryFeedback` · `RequestIdr` · `ClipboardSync` · `AuthChallenge/AuthResponse` · `HostCommand/HostStatus`。

---

## 6. 视频管线（被控端 → 控制端）

### 6.1 采集

`DXGI Desktop Duplication`（零拷贝显存）→ 失败/混合显卡 `0x887A0004` 时切 `Windows Graphics Capture`（WinRT，仍零拷贝）→ 极端环境 `GDI BitBlt`。三层都实现同一 `CaptureSource` trait，指数退避重试。

- 4 槽 `VramInputRing` 解耦采集线程与编码线程：采集线程持 D3D11 immediate context **< 0.3 ms** 完成 `CopyResource` 即发布，编码线程按 `Condvar` 唤醒消费，杜绝环形碰撞与撕裂。
- HDR：`R16G16B16A16_FLOAT`（scRGB）或 `R10G10B10A2`（HDR10 PQ）在显存内跑 HLSL Reinhard 扩展 Tone-Map，零 CPU 回读。
- 光标：可合成进画面，也可置 `FLAG_CURSOR_OMITTED` 让控制端画原生 Win32 光标（0 ms 跟手）。

### 6.2 转换与编码

- GPU 路径：`ID3D11VideoProcessor` 完成缩放 + BGRA→NV12（BT.709），输出 NV12 纹理经 `MFCreateDXGISurfaceBuffer` 直接喂硬件 MFT。
- 编码器优先级：**AV1 → HEVC → H.264**；NVIDIA 走原生 `nvEncodeAPI64.dll` FFI（ULL preset、`nvEncReconfigureEncoder` <1 ms 改码率、Intra-Refresh、双端确认后 HEVC 4:4:4）；AMD/Intel 走 MF 硬件 MFT；不可用则 inbox 软编。
- 色彩：全链路 BT.709；Full Range 由帧头 flag 显式驱动解码端 shader，避免依赖 MFT 写 VUI。

### 6.3 发送

```
帧 → plan_shards（K 数据 + M 校验，M=0~50%）
   → reed-solomon-simd 编码（零拷贝借用切片）
   → 按路由选路径：
       LAN / RTT<25ms 小 P 帧 → 直接 send_datagram（每 24 片 yield）
       其他 → MicroPacer 独立 OS 线程（高精度定时器 + 自旋尾）
   → RetransmitRing（P 120ms / IDR 320ms / 上限 4 MiB）供 NACK 补片
```

- **背压**：`backlog_limit()` 按路由/码率/帧率算 20 ms 线上预算（LAN 384KB–768KB，P2P 32–192KB，Relay ≤80KB）；IDR 后有 2 帧宽限；关键帧单独有 160–384KB 上限，防止"IDR 撑爆队列→P 帧被丢→再发 IDR"自激。
- **启动平滑**：非 LAN 前 800 ms 码率从 3.5/6 Mbps 斜坡上升到目标值。

### 6.4 接收与呈现

`FecDecoder` 收到任意 K 片即 0-RTT 还原；`broken_chain` 门控拦截孤儿 P 帧，按 RTT 调 12–50 ms 乱序宽限；P 帧 NACK 仅在 RTT < 40 ms 且时间预算内允许。

控制端解码：DXVA 硬件 MFT + 3 槽 VRAM 环（零 PCIe 回读）→ `BatchDecodeScheduler`（≤8 单元 / 4 ms 预算，只呈现最新帧）→ 独立 MMCSS 呈现线程：`IDXGISwapChain1`（`FLIP_DISCARD` + `ALLOW_TEARING`）+ 单 Pass HLSL 一次完成 YUV→RGB、Lanczos/Catmull-Rom 缩放、CAS 锐化、UI 透明纹理合成。

移动端：Android `MediaCodec` 零拷贝直出 `SurfaceView`（含低延迟档位降级与 1200 ms 卡死看门狗）；iOS `AVSampleBufferDisplayLayer` 零队列直显 + 按需 120Hz ProMotion。

---

## 7. 音频管线

- 采集：WASAPI Loopback（48 kHz 立体声），多声道下混 + 软限幅；44.1 kHz 源走连续重采样，不跨包丢样。
- 编码：优先 **Opus 96 kbps**（`mousiki`，`0x20`），每 4 包生成 1 个 XOR-FEC 包（`0x28`）；对端不支持则回落 **IMA-ADPCM 968 B/20 ms**（`0x21`，每包自带预测器，丢包不扩散）。
- 传输：Opus/XOR-FEC 走 QUIC Datagram（不与视频争 BBR 可靠窗口）；ADPCM 走 `0x05` 有序流。
- 接收：`OrderedAudioReceiver` 抖动缓冲（8 帧上限、seq 重排、丢包隐藏、静音后重同步、迟到/重复包丢弃）。
- 反向麦克风：`0x22`，Host 侧 `session_hub` 把多路 Viewer 麦克风混音到同一 WASAPI 输出，软削波保护。
- 桌面音频另有"被控端静音"（断连自动恢复原音量）。

---

## 8. 输入链路

| 事件 | 通道 | 时延特性 |
|---|---|---|
| 鼠标移动（绝对） | `0x23` 13 B Datagram | 0-RTT，丢包不阻塞点击 |
| 鼠标移动（相对/FPS） | `0x25` | 0-RTT，`±32767` 边界校验 |
| 滚轮（含亚格） | `0x26` | 0-RTT，保留原始 `i16 WHEEL_DELTA` |
| 按键 / 鼠标键 | `0x27` 伴随包 + `0x04` 可靠副本 | 序号仲裁，绝不乱序 |
| 文本 / 手柄 | Bi-Stream 0 Protobuf | 可靠 |

`DiscreteInputSequencer` 是这套设计的关键：0-RTT 包按 `input_seq` 连续则立即注入；超前到达则进 64 深度有界重排窗等待可靠副本补洞；重复包直接丢弃。红队单测用 15% 丢包 + 15% 乱序跑 10,000 事件，要求**零丢失、零重复、严格因果序**。

Host 侧：独立高优 OS 输入线程 + `watch` 最新值覆盖槽（1000 Hz 鼠标只注入最新坐标）+ `SendInput`；失焦/释放热键时 `ReleaseAllInput` 防粘键；RawInput 锁鼠支持 `Ctrl+Alt+Shift` 逃逸。

---

## 9. 效率套件与控制面

| 能力 | 实现要点 |
|---|---|
| 文件传输 | 64 KiB 分块、任意 offset 续传、BLAKE3 前缀+整体校验、`file_root` 沙箱防穿越、持久 worker 复用 tools-only ALPN |
| 远程终端 | ConPTY（失败回退管道 shell）、Host 级 `TerminalRegistry` 256 KiB 环形回放、断线不杀进程、重连按 session 回放 |
| 端口映射 | 每条本地 TCP = 1 条 QUIC Bi-Stream，握手后零封装 `copy_bidirectional`，天然背压 |
| 剪贴板 | `GetClipboardSequenceNumber` O(1) 轮询 + BLAKE3 摘要防回环 |
| 手柄 | 动态加载 `ViGEmClient.dll`，4 槽虚拟 Xbox 360；控制端 `xinput1_4.dll` 125 Hz 轮询 + 力反馈回传 |
| 隐私屏 | `WDA_EXCLUDEFROMCAPTURE` 全虚拟桌面置顶穿透窗，物理端黑屏/壁纸，远控端照常采集；进程崩溃即窗口销毁，不会永久黑屏 |
| 系统运维 | 多屏枚举/切屏/改分辨率、锁屏、`SendSAS` 发 CAD、静音、关屏、任务管理器、重启关机、WoL（本地广播或经在线 Host 中继） |

---

## 10. 安全体系

1. **身份**：Ed25519 永久密钥；`DeviceID = "QL-" + Base32(BLAKE3(pubkey)[0..10])`；密钥文件 `0600`。
2. **E2EE**：TLS 1.3 证书公钥即永久身份公钥，双向 pinning；中转服务器只转发密文。
3. **协助码**：Host 只存 `blake3("qlink-salt-v1" || salt || code)`；每次连接下发 16 B nonce，Viewer 回 `blake3("qlink-assist-v1" || nonce || hash)`；恒定时间比较，5 次失败锁定。
4. **账号**：Argon2id PHC 哈希（旧 BLAKE3 哈希登录时透明迁移）；`QLT1.<b64url>.<hex>` 无状态 token + `token_version` 一键全端登出。
5. **Hub 风控**：可信代理 IP 提取、4 层令牌桶限流、Ed25519/HMAC 请求签名 + ±60 s 时间窗 + Nonce 防重放、SHA-256 PoW 人机验证、滑动窗口风险评分、审计环、15 min/24 h 自动封禁、扫描器陷阱。
6. **客户端**：CSP 严格白名单、`disable-devtool` + 反调试、前端注入校验、PIN 锁屏（加盐 SHA-256）、Job Object 生命周期托管。

---

## 11. 服务端（`qlink-hub`）

### 11.1 REST 路由（节选）

```
POST /api/auth/register|login|send-code|login-code|reset-password|refresh|logout-all
POST /api/auth/qr/create        GET /api/auth/qr/status
POST /api/auth/qr/scan|confirm|cancel
GET  /api/auth/me               PATCH /api/account/profile
POST /api/account/password|verify-bind
GET  /api/devices/mine          POST /api/devices/bind
POST /api/devices/{id}/control-session|nudge|unbind
PATCH/DELETE /api/devices/{id}
GET  /api/captcha/challenge
GET  /api/admin/security/status POST /api/admin/security/unban
GET  /api/update/latest         GET /api/update/altstore-source.json
GET  /health   GET /ws
```

### 11.2 WS 状态机

- `RegisterHost` → 校验派生 ID + 签名 + 时间窗 → 占位 `PeerSlot`。
- `ConnectRequest` → 自控/权限/租约/防链式校验 → 盖章 `same_account` → 建 `PendingSession`（30 s TTL，上限 1024，单连接 ≤8）→ 转发 Host。
- `ConnectResponse` → 只接受 Host 通道 → 回传 Viewer，附带 `RelayGrant`（1800 s 有效）。
- `0x04` 二进制帧 → E2EE WS 中转隧道，按 session 双向转发，单边在途 ≤96 帧。
- 心跳 8 s / 超时 20 s；`MAX_PENDING_SESSIONS` 与每连接请求速率（10 s/100 次）双重限流。

### 11.3 账号与设备目录

- 同账号设备一键直连；`device_allows_control` 开关；备注别名、MAC、硬件概况、在线状态。
- 控制租约（`CONTROL_LEASE_TTL_MS`）+ Nudge 抢占提醒。
- 扫码登录完整状态机 `pending → scanned → confirmed/cancel`，120 s 过期。
- OTP：邮箱 SMTP/Resend/Brevo/Webhook；短信阿里云/腾讯云/Webhook。

---

## 12. 客户端功能地图

### 12.1 Windows 主控台（`apps/desktop`，46 个 Tauri 命令）

导航 5 区：**我的设备 / 全部设备 / 文件传输 / 开始协助 / 收藏设备**，加设置中心 5 页：

1. 通用：主题、关闭行为、开机自启、阻止休眠、自动更新（分块下载 + SHA-256 校验）、下载目录、拖拽悬浮窗、剪贴板协助码识别。
2. 安全与账号：资料、改密、邮箱/手机绑定、全端登出、允许被控、协助模式与协助码、协助文件权限、PIN 锁屏。
3. 键鼠与快捷键：18 项功能键录制、仅本地生效键、Mac 修饰键映射。
4. 网络与代理：Hub 地址、本地 Hub 启停、HTTP/SOCKS5 代理与测速、强制中转、WoL、一键网络诊断。
5. 画质与媒体：画质档（自动/8M/14M/30M）与帧率（30–144）解耦、强制软编、默认隐私屏/静音/剪贴板/手柄/麦克风。

设备卡片支持 Quick Launch（指定应用、普通/隐私屏/仅观看/手柄/终端/文件/端口映射）。

### 12.2 Windows 远控窗口（`qlink-viewer-win`，5,513 行 `window.rs`）

悬浮球 + 右侧抽屉 10 页：主 / 画质 / 屏幕 / 外设 / 安全 / 隐私壁纸 / 工具 / 更多 / 系统操作 / 网络。
内置 18 项可自定义快捷键、批注、硬件光标、锁鼠、观看/操控模式、HUD（路由类型、FPS、码率、RTT、丢包、FEC 救回、五段 P50/P99）。

### 12.3 移动端

- 双模式触控（虚拟触控板 / 屏幕直点）、双指缩放平移、PiP。
- 三态键盘：原生输入法直注 UTF-8 / 17 项快捷键面板 / 完整电脑键盘（粘滞与锁定修饰键）。
- 键位映射引擎：单键、组合键、轮盘、鼠标键、滚轮、键盘触发器；横竖屏独立坐标；3D 视角配置（触发区、XY 灵敏度、自动隐藏）；多 Profile 持久化。
- 文件传输页、扫码登录、自动更新、画质/帧率/分辨率/缩放、安全与电源操作。

---

## 13. 构建、测试与发布

```powershell
cargo test --workspace --release -- --test-threads=1   # 216 个测试
npm --prefix apps/desktop ci && npm --prefix apps/desktop run build
npm --prefix apps/desktop run test:security            # 前端红队 12 项
pwsh -File .\scripts\build-desktop-installer.ps1       # NSIS + portable
```

CI：`.github/workflows/release-all.yml` 统一构建 Windows / Android / iOS 并产出 `SHA256SUMS.txt` 与分平台 `.sha256`。
测试分布：核心会话 E2E、弱网压测（80/120/150 ms RTT + 3/5/10% 丢包）、Hub 安全与账号、工具套件安全、移动 FFI 红队、编解码 Phase 3A/3B 压测、Host 多 Viewer 进程压测、极限 soak。

---

## 14. 文档与代码的偏差（需要知道的"名不副实"点）

| 文档说法 | 代码实情 |
|---|---|
| `accounts.rs` 头注释写"Salted iterated BLAKE3 10,000 rounds" | 实际主路径是 **Argon2id**，BLAKE3 仅作旧哈希登录时透明迁移 |
| README 说 "22 字节 FEC 媒体头" | 已同时存在 `0x10`(22B) 与 `0x11`(28B v2)，v2 带 10 µs 遥测 |
| README 说"99 项测试全部通过" | 当前源码有 **216** 个测试函数（统计口径不同，非虚标） |
| 文档说"音频 Opus 可选" | 已实装 Opus 96 kbps + 4 包 XOR-FEC，ADPCM 为兼容回落 |
| 文档说"真彩 4:4:4" | 实际是 H.264 高码率 + 原生 4K 清晰模式；真 4:4:4 需 HEVC 且双端硬解确认 |
| `docs/protocol.md` 未列 `0x04` PMTU 与 `0x05` 音频流 | 代码已使用，文档滞后 |

**已修复的历史高危项**（`docs/superpowers/plans/2026-12-04-*.md` 列出，代码已核销）：Governor 帧率阶梯死代码、音频无重排/无纠错、关键帧 28 ms 硬压导致 IDR 洪泛、intra-refresh 被误关、画质命令全量回显锁死 Auto、锁中毒导致进程退出。

---

## 15. 当前工作区状态（重要）

`git status` 显示 **14 个文件、+1122/−344 行未提交改动**，方向是「音频与移动端解码再优化」：

- `qlink-media/audio_jitter.rs`：新增 `OrderedAudioReceiver`（push/drain/buffered）。
- `qlink-win-codec/audio.rs`：44.1→48 kHz 连续重采样、多声道下混 + 软限幅。
- `qlink-core/host.rs`：backlog 预算从 15 ms 放宽到 20 ms，新增 `compute_keyframe_backlog_limit`，低 RTT 直发增加 `rtt < 25 ms` 门控。
- `mobile/android/H264SurfaceDecoder.kt`：+576 行，新增 SPS/PPS/IDR 解析、软解回退、1200 ms 卡死看门狗、输出线程重建。
- iOS `LowLatencyAudioEngine.swift` / `QlinkBridge.swift`：音频引擎与桥接调整。
- 另有 `docs/superpowers/`（未跟踪）与 `.claude/`（未跟踪）。

**含义**：当前 `main` 之上的工作树不是发布态，`dist-release/1.1.10` 产物对应的是更早的提交。任何"以现状打包"的动作都需要先确认这批改动是否要一起发布。

---

## 16. 关键文件索引（接手必读）

| 主题 | 文件 |
|---|---|
| 身份 / TLS pinning / QUIC 参数 | `crates/qlink-net/src/identity.rs` |
| 单 Socket 复用 | `crates/qlink-net/src/mux.rs` |
| 四级连通 / STUN / NAT 分类 | `crates/qlink-net/src/connector.rs` |
| 路径热迁移 | `crates/qlink-net/src/migration.rs` |
| 零 Hub 局域网发现 | `crates/qlink-net/src/lan_discovery.rs` |
| Host 会话引擎 / 背压 | `crates/qlink-core/src/host.rs` |
| Viewer 连接 / 0-RTT 输入 | `crates/qlink-core/src/viewer.rs` |
| 输入序号仲裁 | `crates/qlink-core/src/input_order.rs` |
| FEC 编解码 / 参考链 | `crates/qlink-media/src/fec.rs` |
| 拥塞控制 | `crates/qlink-media/src/governor.rs` |
| 独立发包线程 / NACK 缓存 | `crates/qlink-media/src/pacer.rs` |
| 帧队列 / 依赖门控 | `crates/qlink-media/src/pipeline.rs` |
| 音频抖动与重排 | `crates/qlink-media/src/audio_jitter.rs` |
| 分段延迟遥测 | `crates/qlink-media/src/telemetry.rs` |
| DXGI/WGC/GDI 采集 | `crates/qlink-host-win/src/capture.rs` |
| 多 Viewer 角色与语音混音 | `crates/qlink-host-win/src/session_hub.rs` |
| MF 硬编硬解 | `crates/qlink-win-codec/src/mf_h264.rs` |
| 原生 NVENC | `crates/qlink-win-codec/src/nvenc.rs` |
| 零拷贝呈现 | `crates/qlink-viewer-win/src/presenter.rs` |
| 远控窗口 UI | `crates/qlink-viewer-win/src/window.rs` |
| Hub 信令与风控 | `crates/qlink-hub/src/lib.rs` / `security.rs` |
| 账号与 token | `crates/qlink-hub/src/accounts.rs` |
| 移动端 C-ABI | `crates/qlink-mobile-ffi/src/lib.rs` |
| 桌面进程编排 | `apps/desktop/src-tauri/src/lib.rs` |

---

*本文由代码实测生成，随代码演进应同步更新。*
