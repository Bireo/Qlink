<div align="center">

<picture>
  <source media="(prefers-color-scheme: light)" srcset="./docs/assets/hero-banner-light.png" />
  <source media="(prefers-color-scheme: dark)" srcset="./docs/assets/hero-banner-dark.png" />
  <img src="./docs/assets/hero-banner-dark.png" alt="轻连 Qlink — 跨平台超低延迟远程控制软件" width="100%" />
</picture>

<br />
<br />

<p>
  <a href="./README.md"><img src="https://img.shields.io/badge/简体中文-0284C7?style=for-the-badge" alt="简体中文" /></a>
  <a href="./README.en.md"><img src="https://img.shields.io/badge/English-1E293B?style=for-the-badge" alt="English" /></a>
</p>

<p>
  <a href="https://qlinkapp.top"><img src="https://img.shields.io/badge/Website-qlinkapp.top-0EA5E9?style=flat-square&logo=googlechrome&logoColor=white" alt="Official Website" /></a>
  <a href="https://github.com/Bireo/Qlink/releases/latest"><img src="https://img.shields.io/github/v/release/Bireo/Qlink?style=flat-square&logo=github&label=Release&color=10B981" alt="Latest Release" /></a>
  <a href="https://github.com/Bireo/Qlink/actions/workflows/release-all.yml"><img src="https://img.shields.io/github/actions/workflow/status/Bireo/Qlink/release-all.yml?style=flat-square&logo=githubactions&label=Multi-Platform%20CI" alt="Multi-Platform CI" /></a>
  <a href="https://github.com/Bireo/Qlink/releases"><img src="https://img.shields.io/github/downloads/Bireo/Qlink/total?style=flat-square&color=2563EB&label=Downloads" alt="Downloads" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MIT-64748B?style=flat-square" alt="License: MIT" /></a>
</p>

<p>
  <img src="https://img.shields.io/badge/Windows-x64-0078D6?style=flat-square&logo=windows11&logoColor=white" alt="Windows" />
  <img src="https://img.shields.io/badge/macOS-Universal-111827?style=flat-square&logo=apple&logoColor=white" alt="macOS" />
  <img src="https://img.shields.io/badge/Android-ARM64-3DDC84?style=flat-square&logo=android&logoColor=white" alt="Android" />
  <img src="https://img.shields.io/badge/iOS-16%2B%20Liquid%20Glass-0EA5E9?style=flat-square&logo=apple&logoColor=white" alt="iOS" />
  <img src="https://img.shields.io/badge/Rust-QUIC%20%2B%20RS--FEC-DEA584?style=flat-square&logo=rust&logoColor=black" alt="Rust" />
</p>

<p>
  <b>面向 Windows、macOS、Android 与 iOS 的低延迟远程控制软件 — 四级免费 P2P 优先 · 零拷贝 4K 144Hz GPU 硬编解码 · Ed25519 双向钉扎 E2EE</b>
</p>

<p>
  <a href="https://qlinkapp.top">官方网站</a> ·
  <a href="#下载与安装">下载</a> ·
  <a href="#为什么是-qlink">为什么是 Qlink</a> ·
  <a href="#核心能力">核心能力</a> ·
  <a href="#系统架构">架构</a> ·
  <a href="#实测数据与本地构建">实测与构建</a>
</p>

</div>

---

> [!IMPORTANT]
> **开发与发布规范**：所有贡献者与 AI Agent 必须遵守 [AGENTS.md](AGENTS.md) 与 [docs/RELEASE_RULES.md](docs/RELEASE_RULES.md)。全端安装包、校验清单与更新源统一由 GitHub Releases 分发，服务端仅负责信令、STUN 与备用中转，支持自建单二进制 `qlink-hub`。

---

## 下载与安装

全平台正式构建统一发布于 [GitHub Releases](https://github.com/Bireo/Qlink/releases/latest)（附 `SHA256SUMS.txt`），官网入口见 [qlinkapp.top](https://qlinkapp.top)。重装或覆盖升级不会重置本地永久设备 ID 与 Ed25519 密钥：

| 平台 | 安装包 / 二进制 | 说明 |
| :--- | :--- | :--- |
| **Windows 10 / 11 (x64)** | [`Qlink_*_x64-setup.exe`](https://github.com/Bireo/Qlink/releases/latest) | NSIS 单用户免管理员安装，内置控制端、被控端与本地信令；Win32 Job Object 保证退出自动清理子进程 |
| **macOS (Universal)** | [`Qlink-macOS-*.dmg`](https://github.com/Bireo/Qlink/releases/latest) | 原生通用包，同时支持 Apple Silicon (`arm64`) 与 Intel (`x86_64`) |
| **Android 8.0+ (ARM64)** | [`Qlink-Android-*.apk`](https://github.com/Bireo/Qlink/releases/latest) | Jetpack Compose + `MediaCodec` 零拷贝直出 `SurfaceView`，已通过 16KB 页对齐校验 |
| **iOS 16.0+ (ARM64)** | [`Qlink-iOS-*.ipa`](https://github.com/Bireo/Qlink/releases/latest) | SwiftUI 原生 Liquid Glass + `AVSampleBufferDisplayLayer` 120Hz ProMotion，提供 AltStore / SideStore 自签源 |
| **自建服务端 (Linux x64)** | [`qlink-hub-linux-x64`](https://github.com/Bireo/Qlink/releases/latest) | 单文件 musl 静态二进制（WSS 信令 + STUN + 备用中转），同时提供 Docker 与 Cloudflare Workers 模板 |

---

## 为什么是 Qlink

| 对比维度 | 常见商业远控（限速 / 会员制） | Qlink (MIT 开源) |
| :--- | :--- | :--- |
| **连接路径与费用** | 免费档限制分辨率与帧率，流量默认走商业中转 | 四级免费 P2P 优先（物理网卡 LAN → 公网 IPv6 → STUN/UPnP 穿孔 → 备用中转兜底），无广告与付费墙 |
| **端到端加密边界** | 闭源服务端参与转发，用户无法验证密钥边界 | 本地生成 Ed25519 密钥对派生永久 `QL-*` ID，QUIC TLS 1.3 双向公钥钉扎 E2EE，中转节点无法解密 |
| **帧率与输入延迟** | 常见 30–60 FPS 软编或高缓冲 TCP 通道 | 零拷贝 DXGI + NVENC/AMF/QSV 最高 4K 144Hz（实测 1080p 编码 `3.29 ms/帧`）+ 13 字节 0-RTT 鼠标 Datagram |
| **弱网丢包与花屏** | TCP 队头阻塞或残缺 P 帧导致绿屏马赛克 | QUIC Unreliable Datagrams + `reed-solomon-simd` 自适应纠错 + 严格 `broken_chain` 门控避免残帧花屏 |
| **虚拟网卡与代理干扰** | 安装 Clash / Tailscale / WSL 后局域网误绕外网 | 底层按物理网卡过滤并绕过系统 HTTP 代理，物理局域网保持 `< 1 ms` 直连 |

---

## 核心能力

### 1. 永久 Ed25519 身份与四级免费优先直连

设备首次启动在本地生成 Ed25519 密钥对，派生永久不变的 `QL-XXXX-XXXX-XXXX-XXXX` 设备码，并在 QUIC TLS 1.3 握手阶段执行**双向公钥钉扎（E2EE）**。单 UDP Socket 多路复用 STUN、UPnP、打洞探测、QUIC 与备用中转，自动过滤 `Wintun / Clash / Mihomo / WireGuard / Tailscale / ZeroTier / WSL / Hyper-V / VMware / Docker` 虚拟网卡：

| 优先级 | 链路类型 | 指标与说明 |
| :--- | :--- | :--- |
| **Tier 0** | 物理网卡局域网直连（LAN IPv4 / IPv6） | `< 1 ms` 物理延迟，纯内网直连，零中转流量 |
| **Tier 1** | 公网 IPv6 直连 | 直接穿透运营商 IPv4 CGNAT 与 4G/5G 移动网络 |
| **Tier 2** | IPv4 STUN + UPnP + NAT 感知打洞 | 支持 PRFLX 与对称 NAT 并发穿孔 |
| **Tier 3** | 自建轻量中转兜底（UDP / WebSocket） | 仅直连 `3.2 s` 超时或受限时热切换，全程维持 E2EE |

### 2. 零拷贝 GPU 硬件编解码与 144Hz 管线

- **Windows 被控端**：DXGI 桌面复制零拷贝直通显存 `ID3D11VideoProcessor`（NV12 硬件转换）与 NVENC / AMF / QSV 硬件编码（High Profile CABAC + 0 B 帧 + Low-Latency），支持最高原生 4K 144 FPS；实测 1080p 平均 **`3.29 ms/帧`**（理论 `304.3 fps`）。
- **Windows 控制端**：D3D11 `IMFDXGIDeviceManager` 开启 **DXVA 硬解 + 显存 NV12→BGRA**（实测 1080p **`7.90 ms/帧`**，支持 `1080p ↔ 720p` 热切换）；Direct2D 1:1 原生分辨率像素对齐，缩放路径采用 `HIGH_QUALITY_CUBIC`。
- **Android / iOS / macOS 控制端**：Android `MediaCodec` 零拷贝直出 `SurfaceView`；iOS `AVSampleBufferDisplayLayer` 零队列直显并支持按需 120Hz ProMotion 锁定；macOS 提供原生 Universal 客户端。

### 3. 自适应 RS-FEC、0-RTT 鼠标与多流工具集

- **抗丢包与低队列拥塞控制**：QUIC Unreliable Datagrams (RFC 9221) + `reed-solomon-simd` 自适应纠错（0 RTT 恢复丢包），配合严格 `broken_chain` 门控与主动式 `Governor`（排队延迟超 `35 ms` 即平滑降速）。
- **0-RTT 鼠标独立通道**：指针移动通过 13 字节不可靠 Datagram (`0x23`) 直发，点击与滚轮前自动通过可靠流刷新精确坐标。
- **同隧道多流工具与安全能力**：BLAKE3 断点续传文件传输、防回环双向剪贴板、持久化 ConPTY 远程终端、TCP 内网穿透（`--forward`）、48kHz WASAPI 音频与双向麦克风、ViGEmBus 虚拟 Xbox 360 手柄与力反馈、防窥隐私屏、远程静音/锁屏、WoL 唤醒，以及加盐 BLAKE3 临时协助码。

---

## 系统架构

```mermaid
graph LR
    subgraph VIEWER["跨平台控制端"]
        V_WIN["Windows (Tauri v2 + Direct2D + DXVA)"]
        V_MAC["macOS Universal"]
        V_MOB["Android (Compose) · iOS (SwiftUI)"]
    end

    subgraph NET["单 UDP Socket 四级连通引擎 (qlink-net + qlink-media)"]
        P2P["Tier 0 LAN · Tier 1 IPv6 · Tier 2 NAT 打洞<br/>Ed25519 双向公钥钉扎 E2EE"]
        DAT["QUIC Datagrams (RFC 9221)<br/>RS-FEC 视频流 · 0x23 0-RTT 鼠标"]
        STR["QUIC 多路可靠流<br/>文件传输 · ConPTY · 剪贴板 · 内网穿透"]
    end

    subgraph HUB["自建轻量枢纽 (qlink-hub / CF Workers)"]
        SIG["WSS 信令 · 内置 STUN · Tier 3 备用中转"]
    end

    subgraph HOST["Windows 被控端 (qlink-host-win)"]
        CAP["DXGI 零拷贝抓屏 · NVENC/AMF/QSV<br/>WASAPI 音频 · SendInput · ViGEmBus"]
    end

    V_WIN & V_MAC & V_MOB --> P2P
    P2P --> DAT & STR
    P2P -.->|"信令 / 3.2s 热切兜底"| SIG
    DAT & STR --> CAP
```

---

## 实测数据与本地构建

<details>
<summary><b>实测性能数据（本机实测，非估算值）</b></summary>

测试平台：AMD Ryzen 9 5900HX (8C/16T) · NVIDIA GeForce RTX 3060 Laptop GPU · Windows 11 x64。

| 测试项 | 样本条件 | 实测结果 | 说明 |
| :--- | :--- | :--- | :--- |
| 1080p 零拷贝 GPU 编码 | `NVIDIA H.264 Encoder MFT` · High Profile CABAC · 30 帧 | 平均 **`3.29 ms/帧`**（`304.3 fps`） | VRAM VideoProcessor 直出 NV12，`30/30` 零丢帧 |
| 1080p DXVA GPU 硬解 | `Microsoft H264 Video Decoder MFT` (`hw=true`) · 60 帧 | 平均 **`7.90 ms/帧`** | 40 帧 1080p + 20 帧 720p 热切换，0 显存泄漏 |
| 端到端 QUIC + RS-FEC + 0-RTT 鼠标 | 局域网直连与备用中继全链路（10 轮连续压测） | `20/20` 通过，单轮 `0.68–0.92 s` | 覆盖建链、FEC 恢复、控制流、光标与 `0x23` 鼠标 |
| 自动化测试门禁 | 全量 Rust `--release` + 桌面端安全回归 | **99 项全部通过**，Release 0 警告 | Rust 87 项 + 桌面端安全 12 项 |

</details>

<details>
<summary><b>Workspace 结构、本地编译与自建服务端</b></summary>

#### Workspace 结构

| Crate / 目录 | 职责 |
| :--- | :--- |
| `crates/qlink-proto` | 零 `protoc` 依赖的 `prost` 控制协议、22 字节 FEC 媒体头与 13 字节 `0x23` 0-RTT 鼠标报文 |
| `crates/qlink-net` | Ed25519 永久身份、物理网卡过滤、RFC 5389 STUN、单 Socket 多路复用、四级连通竞速与信令 |
| `crates/qlink-media` | `reed-solomon-simd` 自适应 FEC（严格 `broken_chain`）、主动式拥塞控制 `Governor` 与批量解码调度 |
| `crates/qlink-core` | Windows 与移动端共用的 Host/Viewer 核心 SDK（对称收敛、3.2 s 热切中继、时间分散 Pacing） |
| `crates/qlink-win-codec` | Windows Media Foundation H.264 零拷贝硬件编解码与 WASAPI 48kHz 音频 |
| `crates/qlink-host-win` / `qlink-viewer-win` | Windows 被控端与 Direct2D 远控渲染控制端 |
| `crates/qlink-tools` / `qlink-advanced` | ConPTY 终端、BLAKE3 断点续传、内网穿透、剪贴板、ViGEmBus 手柄、隐私屏、加盐协助码、WoL |
| `crates/qlink-hub` | 单二进制自建服务端（WSS 信令、账号/设备目录、内置 STUN、备用 UDP 中转、Ed25519 防重放与限流） |
| `crates/qlink-mobile-ffi` | Android / iOS C-ABI 核心库（`qlink_mobile.h`） |
| `apps/desktop` · `mobile/` · `deploy/` | Tauri v2 桌面主控台、Android/iOS 原生端、Docker / Caddy / Nginx / Cloudflare Workers 部署模板 |

主要第三方许可见 [THIRD_PARTY.md](THIRD_PARTY.md)，线协议说明见 [docs/protocol.md](docs/protocol.md)。

#### 本地开发与打包

```powershell
git clone https://github.com/Bireo/Qlink.git
cd Qlink

# 全量 Rust 单元与端到端测试
cargo test --workspace --release -- --test-threads=1

# 桌面端前端构建与安全回归测试
npm --prefix apps/desktop ci
npm --prefix apps/desktop run build
npm --prefix apps/desktop run test:security

# 打包 Windows NSIS 安装包
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-desktop-installer.ps1
```

#### 本地联调与自建服务端

```powershell
# 1. 启动单二进制服务端（信令 9000 + STUN 3478 + 备用中转 3479）
cargo run --release --bin qlink-hub -- --public-host 127.0.0.1

# 2. 启动 Windows 被控端（打印永久 Device ID）
cargo run --release --bin qlink-host-win

# 3. 启动 Windows 控制端（优先免费 LAN/P2P；可选 --forward / --shell / --assist-code）
cargo run --release --bin qlink-viewer-win -- --target QL-XXXX-XXXX-XXXX-XXXX

# 可选：以 SYSTEM 服务安装被控端（支持锁屏与 UAC 弹窗控制）
.\scripts\install-host-service.ps1 -HubUrl "wss://your-hub.example.com/ws" -PrivacyScreen
```

- **Docker Compose / 反向代理**：见 [deploy/.env.example](deploy/.env.example)、[deploy/docker-compose.yml](deploy/docker-compose.yml)、[deploy/Caddyfile](deploy/Caddyfile) 与 [deploy/nginx-qlink-hub.conf](deploy/nginx-qlink-hub.conf)。
- **Cloudflare Workers**：配置 `deploy/cf-hub/wrangler.toml` 后执行 `npx wrangler deploy`。

</details>

---

## 参与贡献、许可与赞赏

- 贡献指南：[CONTRIBUTING.md](CONTRIBUTING.md) · 安全策略：[SECURITY.md](SECURITY.md) · 行为准则：[CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)
- 开源协议：[MIT License](LICENSE) · 问题与讨论：[Issues](https://github.com/Bireo/Qlink/issues) · [Discussions](https://github.com/Bireo/Qlink/discussions)

<details>
<summary><b>赞赏支持（软件永久免费开源无广告）</b></summary>
<br />
<div align="center">
  <table>
    <tr>
      <td align="center" width="240">
        <img src="docs/assets/sponsor/wechat.jpg" width="180" alt="微信赞赏码" /><br />
        <sub>微信支付</sub>
      </td>
      <td align="center" width="240">
        <img src="docs/assets/sponsor/alipay.jpg" width="180" alt="支付宝赞赏码" /><br />
        <sub>支付宝</sub>
      </td>
    </tr>
  </table>
</div>
</details>

More from Bireo: [Biro](https://github.com/Bireo/Biro) · [Qlink](https://github.com/Bireo/Qlink) · [QDisk](https://github.com/Bireo/QDisk) · [ShipForge](https://github.com/Bireo/ShipForge) · [solidworks-modeling-skill](https://github.com/Bireo/solidworks-modeling-skill)

<div align="center">
  <br />
  <a href="https://star-history.com/#Bireo/Qlink&Date">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Bireo/Qlink&type=Date&theme=dark" />
      <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=Bireo/Qlink&type=Date" />
      <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=Bireo/Qlink&type=Date" width="680" />
    </picture>
  </a>
</div>
