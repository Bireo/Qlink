# 轻连 Qlink — 软件功能全景与技术详细介绍

> **轻连 Qlink** 是一款面向 **Windows、Android 与 iOS** 的跨平台超低延迟远程控制与跨端效率软件。  
> 基于 **Rust + QUIC (RFC 9000/9221) + 自适应 RS-FEC + 零拷贝 GPU 硬件编解码** 构建，坚持**免费直连与 P2P 优先、双向 Ed25519 端到端加密（E2EE）、MIT 开源无广告**。

---

## 目录

- [1. 产品定位与整体架构](#1-产品定位与整体架构)
- [2. 网络通信与四级免费优先直连](#2-网络通信与四级免费优先直连)
- [3. 视音频超低延迟引擎与零拷贝 GPU 管线](#3-视音频超低延迟引擎与零拷贝-gpu-管线)
- [4. 抗弱网传输、拥塞控制与零花屏机制](#4-抗弱网传输拥塞控制与零花屏机制)
- [5. 极速输入系统、硬件光标与外设直通](#5-极速输入系统硬件光标与外设直通)
- [6. 跨端效率套件（QUIC 多流并发）](#6-跨端效率套件quic-多流并发)
- [7. 隐私保护、系统运维与全链路安全防护](#7-隐私保护系统运维与全链路安全防护)
- [8. 全平台客户端功能详解](#8-全平台客户端功能详解)
- [9. 账号体系、服务端与自建部署方案](#9-账号体系服务端与自建部署方案)
- [10. 命令行工具（CLI）与高级场景速查](#10-命令行工具cli与高级场景速查)
- [11. 真机实测性能与工程模块清单](#11-真机实测性能与工程模块清单)

---

## 1. 产品定位与整体架构

### 1.1 平台支持矩阵

| 平台 | 角色 | 技术栈 | 发行形式 | 系统要求 |
| :--- | :--- | :--- | :--- | :--- |
| **Windows** | 主控台 + 控制端 + 被控端 + 本地 Hub | Tauri v2 + React/TS + 纯 Rust Win32/Direct2D/D3D11 + Media Foundation / 原生 NVENC | 统一极简圆角自解压安装版（支持免管理员安装、自定义路径按需 UAC 提权、独立更新小窗与卸载界面）、绿色便携 ZIP、SYSTEM 服务 | Windows 10 / 11 (x64) |
| **Android** | 移动控制端 | Kotlin + Jetpack Compose + CMake JNI + `MediaCodec` + `AudioTrack` | APK（支持 `arm64-v8a` / `x86_64`，16KB 页对齐） | Android 8.0+ |
| **iOS** | 移动控制端 | Swift + SwiftUI + `AVSampleBufferDisplayLayer` (VideoToolbox) + `AVAudioEngine` | IPA（支持 `arm64`，120Hz ProMotion） | iOS 16.0+ |
| **服务端 (Hub)** | 信令 + 账号 + STUN + 备用中转 | Rust (Axum + Tokio) 或 Cloudflare Workers (Durable Objects) | 单二进制、Docker Compose、Cloudflare 无服务器部署 | Linux / Windows / CF Workers |

### 1.2 系统分层架构

```mermaid
flowchart TB
    subgraph Clients["多端交互层"]
        WDesk["Windows 桌面主控台<br/>(Tauri v2 + React)"]
        WView["Windows 远控渲染窗口<br/>(Direct3D 11 / Direct2D 1.1)"]
        And["Android 原生控制端<br/>(Jetpack Compose + MediaCodec)"]
        iOS["iOS 原生控制端<br/>(SwiftUI + VideoToolbox)"]
    end

    subgraph Core["共享 Rust 核心引擎"]
        FFI["qlink-mobile-ffi (零开销 C-ABI)"]
        CoreSDK["qlink-core (Host / Viewer 核心调度)"]
        Media["qlink-media (RS-FEC / Hybrid NACK / Governor / Micro-Pacer)"]
        Tools["qlink-tools & qlink-advanced<br/>(文件 / 终端 / 穿透 / 剪贴板 / 手柄 / 隐私屏 / WoL)"]
        Net["qlink-net (四级连通竞速 / 单Socket复用 / 热迁移 / 零Hub局域网发现)"]
        Proto["qlink-proto (控制 Protobuf + v1/v2 媒体头 + 0-RTT 输入报文)"]
    end

    subgraph HostWin["Windows 被控端引擎"]
        Cap["DXGI / WGC / GDI 三级采集 + 4槽 VRAM 环"]
        Codec["原生 NVENC / MF 硬编解码 (H.264 / HEVC / AV1) + WASAPI"]
        Sys["SendInput / 硬件光标 / 多屏 / 电源 / SYSTEM 服务"]
    end

    subgraph Server["轻量信令与兜底服务 (E2EE 不可解密)"]
        Hub["qlink-hub (WSS 信令 + 账号 + STUN + UDP/WS 备用中转)"]
        CFHub["Cloudflare Workers Durable Objects (无服务器信令/WS 中转)"]
    end

    WDesk --> WView
    WDesk --> HostWin
    And --> FFI
    iOS --> FFI
    FFI --> CoreSDK
    WView --> CoreSDK
    HostWin --> CoreSDK
    CoreSDK --> Media & Tools & Net
    Media & Tools & Net --> Proto
    Net <--> Hub
    Net <--> CFHub
```

---

## 2. 网络通信与四级免费优先直连

### 2.1 永久加密身份与端到端加密（E2EE）

- **本地永久设备 ID**：每台设备首次启动时在本地生成 **Ed25519 密钥对**，通过 BLAKE3 派生永久不变的设备码 `QL-XXXX-XXXX-XXXX-XXXX`（同时派生便于口述输入的 9 位短码）。密钥独立保存在用户配置目录，重装或升级不会改变设备 ID。
- **双向公钥钉扎（Mutual Pinning）**：建立 QUIC TLS 1.3 连接时，控制端与被控端在握手层直接校验对端 Ed25519 公钥指纹。**即便流量经过备用中转服务器，服务端也无法解密任何画面、音频、文件、终端或键鼠数据**。

### 2.2 四级免费优先连通策略

底层采用**对称收敛（Symmetric Convergence）**机制：被控端在打洞竞速期间同步监听 QUIC 接入并保持中继预武装，彻底避免双端路径分裂。

| 优先级 | 链路类型 | 核心机制与特点 |
| :---: | :--- | :--- |
| **Tier 0** | **物理网卡局域网直连（LAN IPv4 / IPv6）** | `< 1 ms` 物理延迟，纯内网直连，不消耗公网与中转带宽 |
| **Tier 1** | **公网 IPv6 直连** | 绕过国内 IPv4 CGNAT 与运营商双层 NAT，直通 4G/5G 移动网络与宽带 |
| **Tier 2** | **IPv4 STUN + UPnP + NAT 感知打洞** | 支持 RFC 5389 多源 STUN 探测、NAT 类型自动分类、UPnP 端口映射、PRFLX 发现以及针对**对称 NAT 的步长预测 + 生日攻击并发穿孔** |
| **Tier 3** | **轻量备用中转兜底（UDP / WebSocket）** | 仅在直连超时（默认 3.2 s～4.5 s 宽限）或网络受限时自动热切换，仍维持全程 E2EE；支持手动强制走中转 |

### 2.3 智能网卡过滤与底层协议优化

- **虚拟网卡严格过滤**：自动屏蔽 `Wintun / Clash / Mihomo / WireGuard / Tailscale / ZeroTier / WSL / Hyper-V / VMware / Docker` 及代理假 IP，防止局域网误走代理隧道导致高延迟或断连。
- **可选 Overlay Mesh 放行**：针对自建组网用户（如 EasyTier / Tailscale 等），支持通过 `--allow-overlay-nic` / `QLINK_ALLOW_OVERLAY_NICS` 显式放行指定网卡或网段。
- **单 UDP Socket 零冲突多路复用**：利用 RFC 9000 QUIC Fixed Bit (`0x40`) 正交特性，在同一个 UDP Socket 上无冲突复用 4 种协议：
  - `0x00 / 0x01`（含 Magic Cookie `0x2112A442`）：RFC 5389 STUN 探测
  - `0x02`：Qlink P2P Probe（26 字节带 BLAKE3 MAC 鉴权的 PING/PONG 穿孔探针）
  - `0x03`：Qlink Relay Envelope（仅 17 字节开销的中转封装）
  - 其余 `(b0 & 0x40) != 0`：标准 QUIC v1 报文
- **隧道级无感热升迁与断网热迁移（`PathMigrationController`）**：中转建连后可在后台按指数退避持续探测 P2P 直连，连续 3 次带签名 Probe 验证通过后通过 `SwitchPath` 原子热切至直连并重置拥塞控制基线；遇到链路失活时可自动触发单边救援迁移。
- **零 Hub 局域网盲化发现（`LanBeaconAdvertiser`）**：同账号设备可通过带随机 Nonce 的盲化 UDP 信标在无中心服务器环境下于 `< 500 ms` 内互相发现，零明文泄露设备身份；同时支持手动直连局域网 IP（自动拒绝公网 IP 误用）。
- **LAN DF-PMTU 自适应探测**：在局域网直连下自动发起不分片（Don't Fragment）PMTU 探测，成功时将分片载荷提升至 `1410 B`（减少约 20% 分片数与包头开销），探测失败（如 PPPoE/VLAN/VPN）自动回落至 `1140 B` 安全值。
- **快速心跳与抢占重连**：信令采用 `8 s` 心跳与 `20 s` 超时机制清理僵尸会话；控制端重连时自动抢占旧会话，并在 `< 10 ms` 内释放旧 GPU 编码器与 DXGI 通道。

---

## 3. 视音频超低延迟引擎与零拷贝 GPU 管线

### 3.1 Windows 被控端采集与编码管线

- **三级无缝屏幕采集链路（`DXGI → WGC → GDI`）**：
  - 优先使用 **DXGI Desktop Duplication** 显存零拷贝采集；
  - 针对双显卡笔记本（Optimus 核显输出 + 独显计算）或切屏导致的 DXGI 异常（如 `0x887A0004` / `0x80070057`），秒级无缝切换至 **WinRT Windows Graphics Capture (WGC) 显存零拷贝采集**；
  - 极端兼容环境下兜底 **GDI** 采集，并采用指数退避重试防止卡顿。
- **4 槽 VRAM 显存输入环（`VramInputRing`）**：将屏幕采集线程与编码线程彻底解耦，采集锁屏/写入耗时 `< 300 μs`，零内存碰撞。
- **双引擎 GPU 硬件编码与多编解码器自动协商**：
  - **多编码格式协商**：支持 **AV1 → HEVC (H.265) → H.264** 按双端硬件能力自动协商最佳编解码器。
  - **原生 NVENC 直通（`nvEncodeAPI64.dll`）**：支持 Ultra-Low-Latency (ULL) 调优、**`< 1 ms` 零卡顿动态调整码率**、Spatial AQ 画质增强、Intra-Refresh 帧内刷新，以及在双端硬解均确认支持时开启 **HEVC 4:4:4**。
  - **Windows Media Foundation 硬件 MFT**：兼容 **NVIDIA NVENC / AMD AMF / Intel QSV**，优先启用 High Profile (CABAC) + 0 B 帧 + 低延迟模式；不支持硬件或显式开启 `--software-encoder` 时自动回退软编。
  - **原生 4K & 144 FPS**：默认最高支持 `3840×2160` 与 `5..144 FPS`，支持按真实屏幕分辨率进行 `100% / 85% / 75% / 50%` 实时缩放与热重建。
- **全链路色彩校正与 HDR 显存映射**：
  - 统一 **BT.709** 色域标准，消除传统 BT.601 偏色（实测 RGB 误差 `< 4/255`），支持经帧头标记驱动 Full Range 解码渲染。
  - 内置 **HDR FP16 / HDR10 PQ 显存 Tone-Map HLSL Shader**，开启 Windows HDR 时直接在显存完成色调映射，零 CPU 回读，无过曝发灰。
- **高精度多媒体调度（`HiResWaiter`）**：自动开启 Per-Monitor DPI v2 感知，调用 Win32 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` 绕过 Windows 15.6 ms 默认时钟粒度，并禁用 Windows 11 电源/定时器节流（Power Throttling）。

### 3.2 多端零拷贝硬解与渲染

| 客户端 | 解码方案 | 渲染与显示优化 |
| :--- | :--- | :--- |
| **Windows 控制端** | D3D11 `IMFDXGIDeviceManager` **DXVA 硬件解码** + 3 槽 VRAM 环形缓冲（零 PCIe 回读） | **独立高优 D3D11 / Direct2D 1.1 呈现线程**：与解码器共享同一颗 `ID3D11Device`；`IDXGISwapChain1`（`FLIP_DISCARD` + `ALLOW_TEARING`）；单 Pass HLSL Shader 一次性完成**视频 CAS 锐化 + UI 离线透明纹理合成**；1:1 原生分辨率走 `NEAREST_NEIGHBOR` 像素级对齐，缩放走 `HIGH_QUALITY_CUBIC` 锐利重采样 |
| **Android 控制端** | `MediaCodec`（开启 `KEY_LOW_LATENCY` 及厂商低延迟扩展） | 零拷贝直出 `SurfaceView`，搭配独立高优先级输出线程与关键帧队列管理（`KeyframeQueue`），消除 1 帧等待停顿 |
| **iOS 控制端** | VideoToolbox 硬件解码（Annex-B 转 AVCC `CMSampleBuffer`） | 零队列直送 `AVSampleBufferDisplayLayer`，按需启停 **120Hz ProMotion** 帧率锁定 |

### 3.3 双向低延迟音频系统

- **桌面音频捕获与播放**：被控端通过 **WASAPI Loopback** 捕获系统默认音频输出，控制端分别通过 Windows WASAPI Render、Android `AudioTrack`（`PERFORMANCE_MODE_LOW_LATENCY`）与 iOS `AVAudioEngine` 播放。
- **双向远程麦克风**：控制端可采集本地麦克风音频回传至被控端播放（支持实时开关）。
- **抗丢包自包含编码**：采用纯 Rust 实现的 **48 kHz 立体声自包含 IMA-ADPCM**（每 20 ms 音频帧 968 字节，加 9 字节音频头共 977 字节 `< 1200 B` MTU），每包独立携带预测状态，单包丢弃绝不扩散爆音。

---

## 4. 抗弱网传输、拥塞控制与零花屏机制

### 4.1 自适应 RS-FEC 与严格参考链防花屏

- **0-RTT 纠错恢复**：视频帧通过 QUIC Unreliable Datagrams（RFC 9221）与 `reed-solomon-simd` 切分为 `K` 个数据分片和 `M` 个校验分片（动态冗余 `0%～35%`），接收端收到任意 `K` 个分片即可在 0 RTT 内还原整帧。
- **严格 `broken_chain` 门控**：当参考帧超过重排窗口仍不可恢复或出现 `frame_id` 缺口时，发送端与接收端同步拦截所有孤儿 P 帧，彻底杜绝绿屏/马赛克花屏，并按 RTT 动态冷却（局域网 `80 ms`）快速请求完整 IDR 关键帧恢复。
- **RTT 自适应乱序宽限**：`FecDecoder` 根据实时 RTT 动态调节乱序容忍窗口（`12 ms～50 ms`），吸收 Wi-Fi / 4G / 5G 跨网抖动，避免误触发 IDR 风暴。

### 4.2 Hybrid NACK 选择性补片与 Micro-Pacer

- **Hybrid NACK（14 字节 `0x24` 报文）**：
  - 发送端维护有界 `RetransmitRing`（P 帧缓存 120 ms，IDR 关键帧 320～480 ms，内存硬上限 `4 MiB`）。
  - 接收端在时间预算门控下（仅 `RTT < 40 ms` 且 `frame_age + rtt * 1.2 < reorder_grace` 允许 P 帧补片，高 RTT 下仅允许关键帧补片）发起精准丢片重传请求。
  - 发送端收到 NACK 后立即进入**高优抢占队列**补发缺失分片（带 12 ms 单片冷却防放大）。
- **独立 OS 线程 Micro-Pacer**：
  - 脱离 Tokio 异步调度器，在独立高优先级 OS 线程上利用高精度定时器做亚毫秒级发包平滑；
  - 局域网或超低 RTT（`< 15 ms`）直通零等待；跨网路径自动摊平发包（单帧封顶 `≤ 8 ms`），显著压低路由器缓冲队列堆积。

### 4.3 主动式拥塞控制（`Governor`）与微秒级分段遥测

- **低膨胀主动降速**：持续跟踪动态 `base_rtt_ms`（每 45 s 刷新基线），当排队延迟超过 `+35 ms`（连续 2 次确认防锯齿）或丢包率超标时主动平滑降速，排队延迟回落至 `18 ms` 内平滑恢复，记录 `broken_at` 上限防震荡并在 60 s 后探测提速。
- **码率 + 帧率双维度自适应**：自动画质下支持下探至 `800 kbps` 保底，若仍拥塞则沿 13 档 FPS 阶梯 `[144, 120, 90, 60, 45, 30, 24, 20, 15, 12, 10, 8, 5]` 逐级平滑降帧，保障操作不断流；严格隔离网络丢包与本地解码丢帧，绝不在局域网误降码率。
- **10 μs 精度全链路分段遥测（v2 帧头 `0x11`）**：协议头内嵌采集耗时、编码耗时与发送时间戳，控制端实时统计 **采集 / 编码 / 网络+FEC / 解码 / 呈现** 五大阶段的 **P50 / P99 延迟** 与 **呈现抖动（Jitter P99）**，并在远控 HUD 中可视化展示。

---

## 5. 极速输入系统、硬件光标与外设直通

### 5.1 0-RTT 键鼠与防粘键架构

- **0-RTT 独立输入通道**：
  - 绝对坐标鼠标移动通过 **13 字节不可靠 QUIC Datagram（`0x23`）** 直发，彻底绕开可靠控制流队头阻塞；
  - 同步支持**相对鼠标移动（`FastMouseRelDatagram`）**、**亚格高精度滚轮（`FastWheelDatagram`）** 与 **离散键鼠事件（`FastDiscreteInputDatagram`）**；
  - 搭配 30 ms 静止可靠尾包 + 统一 `seq` 序号防乱序回跳，在点击与滚轮事件前自动可靠刷新精确坐标，兼顾极速跟手与精准点击。
- **1000Hz 游戏鼠标合并与独立注入线程**：控制端采用最新坐标覆盖合并器（`FastMouseCoalescer`），被控端通过独立高优 OS 输入线程 + `watch` 最新值通道调用 `SendInput` 注入，彻底消除 1000Hz 鼠标洪泛与卡顿。
- **失焦防粘键保护**：当远控窗口失去焦点或触发释放热键时，自动发送 `ReleaseAllInput` 释放所有按住的键盘与鼠标按键。

### 5.2 原生硬件光标与游戏鼠标锁定

- **Win32 原生硬件光标（0 ms 跟手）**：控制端通过 `CreateIconIndirect` 直接渲染 13 种 Windows 11 动态光标形态，并根据画面缩放比例自动缩放光标尺寸；操控模式下自动隐藏被控端重复光标，观看模式下自动恢复显示。
- **全屏独占游戏 RawInput 锁鼠**：支持切换 RawInput 相对鼠标锁定模式（按 `Ctrl + Alt + Shift` 随时逃逸解锁），适配 3D 第一人称/第三人称全屏独占游戏。

### 5.3 虚拟 Xbox 360 手柄与力反馈直通

- **零编译依赖动态 FFI**：被控端运行时动态加载 `ViGEmClient.dll` 连接 **ViGEmBus** 驱动，支持最多 **4 个虚拟 Xbox 360 手柄槽位（`0..3`）**；控制端通过 `xinput1_4.dll` 以 **125 Hz** 轮询本地物理手柄状态，并将被控端游戏产生的双马达力反馈震动（`GamepadRumble`）实时回传至控制端手柄。

### 5.4 自定义快捷键与 Mac 键位映射

桌面端支持高度自定义键位方案（自动序列化传递给远控窗口生效）：

- **18 项内置功能快捷键**（均可自由修改或清空）：
  - 解锁/切换被控端鼠标（默认 `Ctrl + Alt + Enter`）
  - 解除防窥隐私模式（默认 `Ctrl + Alt + P`）
  - 切换上/下一个屏幕（默认 `Ctrl + Alt + ← / →`）
  - 全屏/窗口化切换（默认 `Ctrl + Alt + F`）
  - 显示/隐藏悬浮球（默认 `Ctrl + Alt + G`）、工具栏（默认 `Ctrl + \`）
  - 进入/退出小窗模式（默认 `Ctrl + Alt + U`）
  - 切换观看/操控模式（默认 `Alt + Shift + V`）
  - 开关批注（默认 `Alt + Shift + D`）
  - 以及：控制端静音、老板键（一键隐藏/显示所有客户端窗口）、发送 `Ctrl+Alt+Delete`、打开文件传输、开关隐私屏保、立即退出远控、切换远控窗口、开关网络状态 HUD。
- **仅本地生效快捷键列表**：可将指定组合键设为仅在控制端本地响应、不透传给被控端。
- **Mac 修饰键重映射**：独立配置 `Win / Alt / Ctrl` 映射到 `⌘ Command / ⌥ Option / ⌃ Control`。

---

## 6. 跨端效率套件（QUIC 多流并发）

复用同一条 E2EE QUIC 隧道开启独立 Bi-Stream 通道，**与视频/音频流及控制流完全并发，绝不互相阻塞**：

| 通道标识 | 功能模块 | 核心能力 |
| :---: | :--- | :--- |
| **Bi-Stream `0x03`** | **断点续传文件传输 & 目录浏览** | 支持远程目录列表、Windows 磁盘盘符枚举与常用快捷目录、文件 `Stat` 查询、**64 KiB 分块流式上传/下载**；传输前与续传时执行 **BLAKE3 前缀与完整性校验**，中断后可秒级续传；支持被控端 `--file-root` 路径沙箱严格防目录穿越；桌面端支持拖拽文件悬浮窗。 |
| **Bi-Stream `0x02`** | **持久化远程终端（ConPTY）** | 原生 Windows ConPTY / Pipe 终端会话，支持动态调整终端行列数（`RESIZE`）；被控端 `TerminalRegistry` 维护 **256 KiB 环形回放缓冲**，**网络断开不会杀死正在执行的命令**，重连指定会话 ID 即时回放历史输出。 |
| **Bi-Stream `0x01`** | **TCP 端口映射 / 内网穿透** | 支持 `--forward LOCAL_PORT:REMOTE_HOST:REMOTE_PORT`（可多条并发），每条本地 TCP 连接映射 1 条独立 QUIC 双向流，零额外封装全双工拷贝，天然享有 QUIC 流控与背压保护。 |
| **Bi-Stream 0 (Tag 17)** | **双向剪贴板同步** | 跨端实时同步文本剪贴板，基于 **BLAKE3 摘要防回环去重**，杜绝无限循环回声；桌面端额外支持自动识别剪贴板中的协助码邀请信息。 |

---

## 7. 隐私保护、系统运维与全链路安全防护

### 7.1 崩溃自恢复防窥隐私屏

- 基于 Windows `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` 与覆盖全虚拟桌面的置顶穿透窗口实现：
  - **物理旁观者视角**：被控端所有物理显示器瞬间黑屏防窥；
  - **远控视角**：DXGI 采集透明穿透黑屏层，控制端照常清晰操作；
  - **物理紧急解除**：被控端桌面人员随时按 `Ctrl + Alt + Shift + P` 立即退出隐私屏；
  - **崩溃自恢复保障**：隐私黑屏窗口归属于被控端进程，无论是正常断连还是进程意外崩溃，Windows 内核都会立即销毁窗口，**彻底杜绝永久黑屏锁死风险**。

### 7.2 远程系统运维与电源控制

- **多显示器管理**：枚举所有物理/虚拟显示器（支持识别虚拟显示器驱动），远控中一键切换屏幕，支持动态修改与自动恢复远端显示分辨率。
- **系统快捷控制**：远程锁定桌面、断连自动锁屏、远程静音被控端物理扬声器（断连自动恢复原音量）、开关与唤醒显示器、打开任务管理器/资源管理器/记事本/计算器/Windows 系统设置、远程重启与关机。
- **安全组合键（`Ctrl + Alt + Del`）**：被控端通过 `sas.dll!SendSAS` 实现（配合 Windows SYSTEM 服务安装即可在锁屏界面与 UAC 管理员弹窗下正常远控）。
- **Wake-on-LAN（WoL）远程唤醒**：构造标准 102 字节 IEEE 802.3 Magic Packet（连发 3 包提升 Wi-Fi/交换机可靠性），既支持本机局域网直接唤醒，也支持**经远端已在线的 Qlink 主机中继广播**唤醒同一局域网内休眠的兄弟设备。

### 7.3 全链路纵深安全体系

1. **加盐 BLAKE3 零明文挑战-响应协助码**：
   - 支持三种协助策略：**随机一次性 6 位协助码（`XXX-XXX`）**、**自定义固定协助码**、**同账号免密直连（可切换强制协助码验证）**，并支持一键禁止非同账号接入。
   - 协助码明文绝不经过网络传输：被控端仅保存加盐哈希，每次连接下发 16 字节随机 `nonce`，控制端计算一次性证明并做恒定时间比对；**连续错误 5 次自动锁定防爆破**。
2. **客户端 PIN 锁屏**：桌面端支持本地锁定，PIN 码使用加盐 SHA-256 哈希存储，绝不保存明文。
3. **API 防重放签名与风控（Hub + Desktop）**：
   - 支持 **Ed25519 请求签名**，覆盖请求方法、路径、时间戳、随机 Nonce 与 `X-Qlink-Body-Sha256` 摘要，防篡改与重放攻击。
   - 内置 **SHA-256 PoW 工作量证明人机验证**（可配置难度位）、分层 IP 速率限制（Auth / API / Captcha / WS 独立配额）、扫描器陷阱与异常风险评分自动 IP 封禁机制，并提供管理员安全状态查询与解封接口。
4. **账号密码安全**：服务端采用 **Argon2id** 算法加盐哈希密码，支持 `token_version` 一键全端登出吊销所有旧令牌。
5. **进程生命周期与前端加固**：Windows 桌面端使用 **Win32 Job Object** 托管本地被控端、控制端与本地 Hub 子进程，主程序退出时由操作系统自动清理全部子进程；前端严格实施 URL/路径/MAC/命令行注入校验、严格 CSP 与反调试保护。

---

## 8. 全平台客户端功能详解

### 8.1 Windows 桌面主控台（`apps/desktop`）

采用 Tauri v2 + React/TypeScript 构建，配备无边框 DWM 磨砂窗口、浅色 / 深色 / 跟随系统主题切换、自适应系统托盘图标与开机自启管理。

- **主导航与核心视图**：
  - **我的设备 / 全部设备**：实时展示同账号已绑定设备的在线状态、操作系统图标、硬件配置信息（CPU/GPU/内存/分辨率等）、本机已安装桌面应用列表、备注别名、MAC 地址（一键 WoL 唤醒）、多端控制租约状态与**「提醒/抢占通知（Nudge）」**。
  - **设备快捷启动（Quick Launch）**：支持为单台设备配置一键直达入口——指定桌面应用程序、普通远控、隐私屏远控、仅观看模式、手柄模式、远程终端、文件传输、端口映射。
  - **远程协助**：展示本机永久设备码 / 9 位短码与协助码（支持一键复制、刷新与权限开关），快速输入伙伴设备码发起远控，记录最近协助历史，支持剪贴板协助邀请自动识别。
  - **收藏伙伴（Favorites）**：保存常用外部协作设备与备注，方便随时发起连接。
  - **文件传输中心（独立视图）**：双栏（本地 / 远程）文件浏览器，支持目录跳转、文件多选上传/下载与断点续传进度反馈。
- **设置中心（5 大标签页）**：
  1. **通用设置**：主题模式、关闭按钮行为（最小化到托盘 / 退出）、开机自启、阻止本机休眠、自动检查更新与**应用内分块下载 + SHA-256 校验热更新**、文件默认下载目录、拖拽文件悬浮窗、剪贴板协助码识别。
  2. **安全与账号**：个人资料（昵称、简介、头像）、修改密码、绑定/换绑邮箱与手机号、一键登出所有设备、允许本机被控开关、远程协助模式与协助码管理、协助文件传输权限、客户端 PIN 锁屏。
  3. **键鼠与快捷键**：18 项自定义功能快捷键录制、仅本地生效快捷键配置、Mac 修饰键映射配置。
  4. **网络与代理**：自定义 Hub 服务器地址、一键启停内嵌本地 Hub 服务、**HTTP / SOCKS5 代理配置与实时连通性测速**、强制中转开关、WoL 开关、**一键 P2P/NAT/STUN/IPv6 网络诊断报告**。
  5. **画质与媒体**：画质档位（自动 / 高清 8M / 超清 14M / 原画 30M）与帧率（30 / 60 / 90 / 120 / 144 FPS）完全解耦调节、强制软件编码开关、默认隐私屏、默认被控端静音、剪贴板/手柄/麦克风默认开关。

### 8.2 Windows 独立远控渲染窗口（`qlink-viewer-win`）

- 纯暗黑无边框全屏/窗口化渲染，内置可折叠**悬浮球（Floating Rail）**与多级右侧**操作抽屉（Action Drawer）**，交互语言与移动端保持统一：
  - **画质与显示**：自动/流畅/高清/原画切换、30/60/90/120/144 FPS 切换、真彩清晰模式（+35% 码率上限与 4K 解锁）、缩放比例（100%/85%/75%/50%）、多屏幕切换、全屏/小窗模式。
  - **交互与外设**：观看/操控模式切换、硬件光标与游戏锁鼠模式、控制端静音/被控端静音、双向麦克风开关、剪贴板开关、批注模式。
  - **安全与系统快捷操作**：一键防窥隐私屏、断连自动锁屏、立即锁屏、发送 `Ctrl+Alt+Del`、显示桌面、任务视图、打开任务管理器/资源管理器/记事本/计算器/系统设置、重启/关机、手动刷新关键帧（IDR）。
  - **网络状态与延迟 HUD**：实时显示当前路由类型（LAN / IPv6 / P2P / Relay）、实时帧率/码率/RTT/丢包率/FEC 救回帧数、编解码管线状态（硬件编码 + DXGI 零拷贝），以及 5 阶段微秒级 P50/P99 延迟明细。

### 8.3 Android 与 iOS 原生移动控制端（`mobile/android` & `mobile/ios`）

双端均基于共享 Rust C-ABI 核心库（`qlink-mobile-ffi`），采用 **Liquid Glass 视觉设计体系** 与原生零拷贝渲染管线，提供高度一致的旗舰级移动远控体验：

- **双模式触控交互**：支持**虚拟触控板模式**（精准操控桌面指针、双指滚动、手势拖拽）与**屏幕直点模式**自由切换，支持双指捏合缩放与画面平移；Android 支持**画中画（PiP）**挂起观看。
- **三态虚拟键盘面板（`TriModalKeyboardPanel`）**：
  1. **输入法模式**：无缝调用手机原生中英文/语音输入法，直接将 UTF-8 文本注入远端 PC；
  2. **快捷键面板**：内置 17 种常用组合键（复制/粘贴/剪切/全选/撤销/重做/保存/查找/`Alt+Tab`/`Win+D`/`Win+R`/`Win+E`/`Win+Shift+S`/任务管理器/`Ctrl+Alt+Del` 等），支持自定义增删与一键粘贴剪贴板；
  3. **完整电脑键盘**：支持 Shift 符号切面、Fn 功能键翻页，以及 `Ctrl / Shift / Alt / Win` **单次粘滞与长按锁定**双模式。
- **专业游戏键位映射引擎（`RemoteKeymapEngine`）**：
  - 支持 6 类自定义虚拟控件：**单键、组合键、自定义轮盘（Radial Wheel）、鼠标左右中键、滚轮、键盘触发器**；
  - 支持**横屏与竖屏独立坐标布局**，可视化拖拽编辑与大小调节；
  - 支持 **3D 游戏视角操控配置**（跟随鼠标移动 / 左中右键按住拖拽、全屏或右半屏触发区、X/Y 轴独立灵敏度、自动隐藏虚拟键）；
  - 内置多套键位方案（Profile）并持久化到本地，支持随时新建、编辑与切换。
- **多级功能抽屉与配套能力**：覆盖画质/帧率/分辨率/缩放、外设管理、安全隐私（防窥屏、自动解锁配置）、网络状态监控、系统电源操作、**独立移动端文件传输页**，以及**手机扫码授权桌面端登录**。

---

## 9. 账号体系、服务端与自建部署方案

### 9.1 完整账号与设备目录服务

服务端（`qlink-hub` 与 `cf-hub`）统一提供以下 REST 与 WebSocket 能力：

- **多元登录认证**：用户名/密码登录注册、**手机短信 OTP / 邮箱 OTP 验证码免密登录**、找回密码、**桌面端二维码扫码确认登录**（支持 `pending → scanned → confirmed / cancel` 全状态机与 120 s 过期）。
- **多渠道 OTP 网关**：
  - 邮箱通道：支持 **SMTP / Resend / Brevo / 自定义 Webhook**；
  - 短信通道：支持 **阿里云短信 / 腾讯云短信 / 自定义 Webhook**。
- **设备管理与控制协调**：绑定/解绑设备、修改备注别名与允许控制开关、记录 MAC 地址与硬件概况、查询设备在线状态、管理控制租约与跨端控制提醒（Nudge），并提供软件版本热更新清单下发（`/api/update/latest`）。

### 9.2 三种服务端部署方式

| 部署模式 | 适用场景 | 核心配置与端口 |
| :--- | :--- | :--- |
| **1. 单二进制运行（`qlink-hub`）** | 个人电脑、内网服务器、轻量 VPS | 单可执行文件集成 WSS 信令（默认 `TCP 9000`）+ 内置 STUN（`UDP 3478`）+ 限速备用中转（`UDP 3479`，支持 `QLINK_RELAY_MAX_MBPS` 限速） |
| **2. Docker Compose + 反向代理** | 生产级自建服务器（阿里云/腾讯云/海外 VPS） | 提供 [docker-compose.yml](../deploy/docker-compose.yml)、[Dockerfile.hub](../deploy/Dockerfile.hub)、[Caddyfile](../deploy/Caddyfile)、[nginx-qlink-hub.conf](../deploy/nginx-qlink-hub.conf) 及一键脚本 `provision-ecs.sh` / `setup-aliyun.sh` |
| **3. Cloudflare Workers（`deploy/cf-hub`）** | 零服务器运维、全球边缘节点接入 | 基于 Durable Objects 实现完整信令、账号、OTP、风控与 WebSocket 中转，`wrangler deploy` 一键上线 |

### 9.3 Windows SYSTEM 服务安装（支持锁屏与 UAC 控制）

使用管理员 PowerShell 运行 [install-host-service.ps1](../scripts/install-host-service.ps1) 可将被控端注册为系统级开机自启服务，从而获得：
- 未登录 Windows 账号时即可远程连接并输入开机密码；
- 远程操作 UAC 管理员提权弹窗不黑屏、不失控；
- 支持系统级 `Ctrl + Alt + Del`（`SendSAS`）发送。

---

## 10. 命令行工具（CLI）与高级场景速查

除图形桌面端外，Qlink 的核心二进制均支持命令行直接编排，适用于自动化运维、无头服务器管理与内网穿透场景：

```powershell
# 1. 启动自建单二进制 Hub 服务端
qlink-hub --public-host your.domain.com --relay-max-mbps 50

# 2. 启动 Windows 被控端（开启防窥隐私屏、随机一次性协助码、沙箱文件根目录）
qlink-host-win --hub-url wss://your.domain.com/ws --fps 120 --bitrate-kbps 20000 --privacy-screen --random-assist-code --file-root C:\Shared

# 3. 启动 Windows 控制端（桌面远控 + 启用手柄与麦克风 + 映射本地端口到远端内网服务）
qlink-viewer-win --target QL-XXXX-XXXX-XXXX-XXXX --assist-code 123-456 --gamepad --mic --forward 15432:127.0.0.1:5432

# 4. 仅打开持久化远程终端（断线不杀进程，重连同 session 名自动回放历史输出）
qlink-viewer-win --target QL-XXXX-XXXX-XXXX-XXXX --shell dev-ops

# 5. 命令行断点续传文件收发 & 远程列目录
qlink-viewer-win --target QL-XXXX-XXXX-XXXX-XXXX --ls "C:\Users"
qlink-viewer-win --target QL-XXXX-XXXX-XXXX-XXXX --download "C:\data\backup.zip" --local .\backup.zip
qlink-viewer-win --target QL-XXXX-XXXX-XXXX-XXXX --upload .\build.exe --remote "C:\deploy\build.exe"

# 6. 独立网络诊断（NAT 类型 / UPnP / STUN RTT / IPv6 / 网卡检测，无需目标设备）
qlink-viewer-win --net-diag

# 7. Wake-on-LAN 唤醒（本地直发 或 经远端在线主机中继唤醒）
qlink-viewer-win --wol AA:BB:CC:DD:EE:FF
qlink-viewer-win --target QL-RELAY-HOST-ID --wol AA:BB:CC:DD:EE:FF

# 8. 一键远程锁屏并退出
qlink-viewer-win --target QL-XXXX-XXXX-XXXX-XXXX --lock-host
```

---

## 11. 真机实测性能与工程模块清单

### 11.1 真机实测性能数据（Release 构建）

测试环境：AMD Ryzen 9 5900HX (8C/16T) · AMD Radeon 核显（驱动 `2560×1440@144Hz`）+ NVIDIA GeForce RTX 3060 Laptop 独显 · Windows 11 x64。

| 测试维度 | 测试条件 | 实测成绩 |
| :--- | :--- | :--- |
| **1080p 零拷贝 GPU 编码** | NVIDIA H.264 MFT · High Profile CABAC | 平均 **`3.29 ms/帧`**（理论 `304.3 FPS`），`30/30` 零丢帧 |
| **1080p DXGI 零拷贝硬解** | DXVA + 3 槽 VRAM 环（仅核显模式） | `p50 = 2.27 ms` / `p95 = 5.85 ms`（`441 FPS`，较旧版 CPU 读回提速 **4.17×**） |
| **2K (2560×1440) 全闭环渲染** | DXVA 零拷贝解码 + Direct2D 1.1 Bicubic 渲染 | `p50 = 2.84 ms` / `p95 = 3.61 ms`（`352 FPS`，提速 **> 5×**，零显存泄漏） |
| **4K (3840×2160) 零拷贝硬解** | DXVA 零拷贝解码 | `p50 = 6.37 ms` / `p95 = 8.37 ms`（`157 FPS`，提速 **5.43×**） |
| **混合显卡 WGC 采集** | 双显卡笔记本触发 DXGI 异常后自动切换 | 实采 `p50 = 6.83 ms`（`~146 FPS`），保持 `hw=true, zero_copy=true` |
| **原生 NVENC 动态调码率** | RTX 3060 ULL 模式热切码率 | 热调整耗时 **`< 1 ms`**，无黑屏卡顿 |
| **弱网抗丢包压测（900 帧）** | 120ms RTT + 5% 丢包 + 25ms 抖动 | **`300/300 (100%)`** 完整还原，FEC 救回 975 分片，`0` IDR 风暴 |
| **端到端鼠标与全功能压测** | 真实 Host 端到端控制压测 | 鼠标均值延迟 **`10.3 ms` / `0 px` 偏移**；LAN 120 帧传输 `p50 = 0.64 ms, p95 = 1.23 ms` |

### 11.2 工程模块总览

| 模块 / 目录 | 核心职责 |
| :--- | :--- |
| `crates/qlink-proto` | 零 `protoc` 依赖的 `prost` 控制/信令协议、v1(22B)/v2(28B) 视频 FEC 帧头、音频头、0-RTT 输入与 NACK 报文 |
| `crates/qlink-net` | Ed25519 永久身份、物理网卡过滤、RFC 5389 STUN、UPnP、单 Socket 复用、四级连通竞速、路径热迁移、零 Hub 局域网发现、DF-PMTU 探测、网络诊断 |
| `crates/qlink-media` | `reed-solomon-simd` 自适应 FEC（严格 `broken_chain`）、Hybrid NACK、Micro-Pacer + `RetransmitRing`、拥塞控制 `Governor`、48kHz IMA-ADPCM、10μs 分段遥测 |
| `crates/qlink-core` | 跨平台 Host / Viewer 核心会话引擎（对称收敛、抢占重连、流复用与调度） |
| `crates/qlink-win-codec` | 原生 NVENC FFI、MF H.264/HEVC/AV1 硬编硬解、4 槽 VRAM 采集环、BT.709/HDR Tone-Map Shader、WASAPI 音频、`HiResWaiter` |
| `crates/qlink-host-win` | Windows 被控端（DXGI/WGC/GDI 采集、独立 OS 输入线程、多屏与分辨率管理、硬件光标提取、系统运维命令） |
| `crates/qlink-viewer-win` | Windows 独立远控窗口（D3D11/D2D1.1 独立呈现线程、CAS 锐化 Shader、Win32 硬件光标、RawInput 锁鼠、悬浮球与多级抽屉、快捷键引擎） |
| `crates/qlink-tools` | QUIC 多流效率套件：断点续传文件传输、持久化 ConPTY 终端、TCP 端口映射、防回环剪贴板 |
| `crates/qlink-advanced` | 崩溃自恢复防窥隐私屏、ViGEmBus 虚拟 Xbox 360 手柄与力反馈、加盐 BLAKE3 协助码、锁屏、Wake-on-LAN |
| `crates/qlink-hub` | 单二进制自建服务端（WSS 信令、账号与设备目录、多渠道 OTP、STUN、UDP/WS 中转、Ed25519 防重放与风控） |
| `crates/qlink-mobile-ffi` | Android / iOS 共享零开销 C-ABI 核心库（`qlink_mobile.h`） |
| `apps/desktop` | Tauri v2 + React/TypeScript Windows 桌面主控台与 NSIS / 便携版打包工程 |
| `mobile/android` & `mobile/ios` | 原生 Jetpack Compose 与 SwiftUI 移动控制端（含三态键盘、游戏键位映射、文件传输、扫码登录） |
| `deploy/` & `deploy/cf-hub` | Docker Compose、Caddy、Nginx、ECS 部署脚本与 Cloudflare Workers Durable Objects 无服务器版 Hub |
| `scripts/` | Windows 安装版/便携版一键构建脚本、SYSTEM 服务安装/卸载脚本、安全与 OTP 配置脚本 |
