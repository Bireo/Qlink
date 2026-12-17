<div align="center">

<img src="docs/assets/logo.png" width="76" height="76" alt="轻连 Qlink Logo" />

# 轻连 Qlink

面向 Windows、macOS、Android 与 iOS 的跨平台超低延迟远程控制软件。基于 Rust、QUIC 与自适应 RS-FEC 构建，免费直连与 P2P 优先、双向 Ed25519 端到端加密、MIT 开源无广告。

[![Latest Release](https://img.shields.io/github/v/release/Bireo/Qlink?style=flat-square&color=2ea043&label=%E6%9C%80%E6%96%B0%E7%89%88%E6%9C%AC)](https://github.com/Bireo/Qlink/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue?style=flat-square)](LICENSE)
[![Platform](https://img.shields.io/badge/Windows%20%C2%B7%20macOS%20%C2%B7%20Android%20%C2%B7%20iOS-0078D6?style=flat-square)](#下载与安装)

**简体中文** | [English](README.en.md)

</div>

> **开发与发布硬性规范**：请所有开发者与 AI Agent 严格遵守 [AGENTS.md](AGENTS.md) 与 [docs/RELEASE_RULES.md](docs/RELEASE_RULES.md)（安装包与更新源 100% 走 GitHub Releases、阿里云零安装包流量、更新简介保持最精简）。

---

## 主要功能

### 1. 永久加密设备 ID 与四级免费优先直连

每台设备首次启动时在本地生成 Ed25519 密钥对，派生永久不变的 `QL-XXXX-XXXX-XXXX-XXXX` 设备码，并在 QUIC TLS 1.3 握手阶段执行**双向公钥钉扎（E2EE）**，即便经备用中转服务器也无法解密视频、音频与键鼠控制流。

底层通过单 UDP Socket 多路复用 STUN、UPnP、打洞探测、QUIC 与备用中转，并严格过滤 `Wintun / Clash / Mihomo / WireGuard / Tailscale / ZeroTier / WSL / Hyper-V / VMware / Docker` 等虚拟网卡，避免局域网走错路径：

| 优先级 | 链路类型 | 说明 |
|---|---|---|
| **Tier 0** | 物理网卡局域网直连（LAN IPv4 / IPv6） | `< 1 ms` 物理延迟，纯内网直连，免中转带宽 |
| **Tier 1** | 公网 IPv6 直连 | 直接穿透国内 IPv4 CGNAT 与 4G/5G 移动网络 |
| **Tier 2** | IPv4 STUN + UPnP + NAT 感知打洞 | 支持 PRFLX 与对称 NAT 生日攻击并发穿孔 |
| **Tier 3** | 自建轻量中转兜底（UDP / WebSocket） | 仅在直连超时（3.2 s）或受限时自动热切换，仍保持全程 E2EE |

连接建链采用**对称收敛（Symmetric Convergence）**：被控端在打洞竞速期间同步监听 QUIC 接入并保持中继预武装，消除路径分裂；信令采用 `8 s` 心跳与 `20 s` 超时快速清退僵尸会话，重连时自动抢占旧会话并在 `< 10 ms` 内释放 GPU 编码器与 DXGI 通道。

### 2. 零拷贝 GPU 硬件编解码与 144Hz 低延迟管线

- **Windows 被控端**：支持 DXGI 桌面复制零拷贝直通显存 `ID3D11VideoProcessor`（NV12 硬件转换）与硬件 H.264 编码器（NVENC / AMF / QSV），优先开启 **High Profile（CABAC）+ 0 B 帧 + Low-Latency**，默认最高支持原生 **4K（3840×2160）** 与 **144 FPS**；实测 1080p 零拷贝 GPU 编码平均耗时 **`3.29 ms/帧`**（理论上限 `304.3 fps`）。
- **Windows 控制端**：挂载 D3D11 `IMFDXGIDeviceManager` 开启 **DXVA GPU 硬解 + 显存 NV12→BGRA 转换**（实测 1080p 平均 `7.90 ms/帧`，支持 `1080p ↔ 720p` 动态热切换）；Direct2D 渲染对 1:1 原生分辨率走 `NEAREST_NEIGHBOR` 像素对齐，缩放时走 `HIGH_QUALITY_CUBIC` 锐利重采样。
- **Android / iOS 控制端**：Android 采用 `MediaCodec` 零拷贝直出 `SurfaceView` + 独立高优先级输出线程消除 1 帧等待停顿；iOS 采用 `AVSampleBufferDisplayLayer` 零队列直显 + 按需启停的 120Hz ProMotion 帧率锁定。

### 3. 自适应 RS-FEC 零花屏与 0-RTT 鼠标通道

- **严格参考链防花屏**：视频流基于 QUIC Unreliable Datagrams（RFC 9221）与 `reed-solomon-simd` 自适应纠错分片（`1100 B` 分片载荷），在丢包时 0 RTT 恢复；当参考帧不可恢复或出现 `frame_id` 缺口时，发送端与接收端同时触发严格 `broken_chain` 门控，拦截所有孤儿 P 帧直至完整 IDR 到来，并按 RTT 动态触发快恢复（局域网 `80 ms` 冷却）。
- **低膨胀主动拥塞控制**：发送端 `Governor` 在排队延迟超过 `35 ms` 时即主动平滑降速（`18 ms` 恢复），配合非局域网动态 `≤ 25 ms` 队列上限与 `1 ms` 时间分散 Pacing，压低跨网 P2P 缓冲区膨胀。
- **0-RTT 鼠标独立通道**：指针移动通过 13 字节不可靠 QUIC Datagram（`0x23`）直发，彻底绕开可靠控制流队头阻塞；在点击与滚轮事件前自动可靠刷新精确坐标，兼顾跟手度与点击准确性。

### 4. 跨端效率套件与端到端安全加固

复用同一条 E2EE QUIC 隧道并发运行多流效率与控制能力：

- **文件传输与剪贴板**：BLAKE3 校验断点续传文件收发、远程目录浏览与防回环双向剪贴板同步。
- **远程终端与内网穿透**：持久化 ConPTY 远程终端、TCP 端口映射（`--forward`），以及 48kHz 立体声 WASAPI 桌面音频与双向麦克风回传。
- **游戏级与隐私安全**：ViGEmBus 虚拟 Xbox 360 手柄与力反馈震动回传、被控端防窥隐私屏、远程静音、锁屏与局域网 Wake-on-LAN 唤醒。
- **全链路安全防护**：第三方远程协助采用**加盐 BLAKE3 挑战-响应协助码**（支持防爆破锁定，同账号设备免密直连）；桌面端与服务端内置 Ed25519 防重放请求签名、IP 限流、PoW 人机验证与严格 CSP。

### 5. 三端原生界面与浅色 / 深色自适应

- **Windows 桌面端**：Tauri v2 + React/TypeScript + Win32/Direct2D 独立远控渲染窗口，支持浅色 / 深色主题与托盘自适应图标，内置画质/帧率/码率解耦调节与自定义快捷键。
- **Android & iOS 移动端**：原生 Jetpack Compose 与 SwiftUI（Liquid Glass 视觉体系），支持双指缩放、虚拟触控板、三态虚拟键盘、自定义游戏键位映射与扫码授权登录。

---

## 下载与安装

支持 **Windows 10 / 11 (x64)**、**Android 8.0+ (arm64-v8a / x86_64)** 与 **iOS 16.0+ (arm64)**，全部产物均在 [GitHub Releases](https://github.com/Bireo/Qlink/releases/latest) 发布：

- **Windows 安装版（NSIS）**：下载 `Qlink_*_x64-setup.exe`（内置控制端、被控端与本地信令服务，支持单用户免管理员安装，退出时通过 Win32 Job Object 自动清理子进程）。
- **Windows 便携版**：下载 `Qlink_*_x64-portable.zip`，解压后直接运行 `Qlink.exe`。
- **Android 控制端**：下载 `Qlink-Android-*.apk` 直接安装（已通过 16KB 页对齐与单 `.so` 校验）。
- **iOS 控制端**：下载未签名 `Qlink-iOS-*.ipa`，可通过 AltStore / SideStore / Sideloadly 或自签工具安装。
- **完整性校验**：每个版本均附带 `SHA256SUMS.txt` 与分平台 `.sha256` 校验文件。

本地设备密钥与配置独立保存在用户应用数据目录，重装或升级不会覆盖永久设备 ID 与个人配置。遇到连接兼容或画面问题，欢迎在 [Issues](https://github.com/Bireo/Qlink/issues) 或 [Discussions](https://github.com/Bireo/Qlink/discussions) 反馈。

---

## 性能数据与本地构建

<details>
<summary>实测性能数据（本机实测，无估算）</summary>

测试环境：AMD Ryzen 9 5900HX (8C/16T) · NVIDIA GeForce RTX 3060 Laptop GPU · Windows 11 x64。

| 测试项 | 样本条件 | 实测结果 | 备注 |
|---|---|---|---|
| 1080p 零拷贝 GPU 编码 | `NVIDIA H.264 Encoder MFT` · High Profile CABAC · 30 帧 | 平均 **`3.29 ms/帧`**（`304.3 fps`） | VRAM VideoProcessor 直出 NV12，`30/30` 零丢帧 |
| 1080p DXVA GPU 硬解 | `Microsoft H264 Video Decoder MFT` (`hw=true`) · 60 帧 | 平均 **`7.90 ms/帧`** | 40 帧 1080p + 20 帧 720p 热切换，0 显存泄漏，全范围色彩精确 |
| 端到端 QUIC + RS-FEC + 0-RTT 鼠标 | 局域网直连 & 备用中继全链路（10 轮连续压测） | `20/20` 全部通过，单轮 `0.68–0.92 s` | 覆盖建链、视频 FEC 恢复、控制流、光标与 `0x23` 鼠标 Datagram |
| 自动化测试门禁 | 全量 Rust `--release` + 桌面端安全回归 | **99 项全部通过**，Release 0 警告 | Rust 87 项（含 Hub 安全/账号/移动端 FFI 红队）+ 桌面端安全 12 项 |

</details>

<details>
<summary>技术栈、本地编译与自建服务端</summary>

#### Workspace 结构

| Crate / 目录 | 职责 |
|---|---|
| `crates/qlink-proto` | 零 `protoc` 依赖的 `prost` 控制协议、22 字节 FEC 媒体头与 13 字节 `0x23` 0-RTT 鼠标报文 |
| `crates/qlink-net` | Ed25519 永久身份、物理网卡过滤、RFC 5389 STUN、单 Socket 多路复用、四级连通竞速与心跳防半开信令 |
| `crates/qlink-media` | `reed-solomon-simd` 自适应 FEC（严格 `broken_chain`）、主动式拥塞控制 `Governor`、有界帧队列与批量解码调度 |
| `crates/qlink-core` | Windows 与移动端共用的 Host/Viewer 核心 SDK（对称收敛、3.2 s 热切中继、时间分散 Pacing） |
| `crates/qlink-win-codec` | Windows Media Foundation H.264 硬件编解码（Zero-Copy NVENC/AMF + DXVA GPU 硬解）与 WASAPI 48kHz 音频 |
| `crates/qlink-host-win` | Windows 被控端（DXGI/GDI、硬件光标、防息屏、`SendInput`、抢占重连与多流效率服务端） |
| `crates/qlink-viewer-win` | Windows Direct2D 远控渲染窗口（`HIGH_QUALITY_CUBIC`、0-RTT 鼠标合并、内置快捷键与工具栏） |
| `crates/qlink-tools` / `crates/qlink-advanced` | ConPTY 终端、BLAKE3 断点续传、内网穿透、剪贴板、ViGEmBus 手柄、隐私屏、加盐协助码、WoL |
| `crates/qlink-hub` | 单二进制自建服务端（WSS 信令、账号与设备目录、内置 STUN、备用 UDP 中转、Ed25519 防重放与限流） |
| `crates/qlink-mobile-ffi` | Android / iOS 零开销 C-ABI 静态/动态核心库（`qlink_mobile.h`） |
| `apps/desktop` | Tauri v2 + React/TypeScript 桌面主控台与 NSIS 打包工程 |
| `mobile/android` & `mobile/ios` | 原生 Jetpack Compose（`MediaCodec`）与 SwiftUI（`AVSampleBufferDisplayLayer`）移动控制端 |
| `deploy/cf-hub` & `deploy/` | Cloudflare Workers Durable Objects 无服务器信令/WS 中转，以及 Docker / Caddy / Nginx 自建模板 |

主要第三方依赖及许可详见 [THIRD_PARTY.md](THIRD_PARTY.md)，协议细节见 [docs/protocol.md](docs/protocol.md)。

#### 本地开发与打包

环境要求：Windows x64、Rust 1.80+、Node.js 20+、PowerShell 7 (`pwsh`)、NSIS 3.x（移动端 CI 通过 `.github/workflows/release-all.yml` 自动构建 Android APK 与 iOS IPA）。

```powershell
git clone https://github.com/Bireo/Qlink.git
cd Qlink

# 全量 Rust 单元与端到端测试
cargo test --workspace --release -- --test-threads=1

# 桌面端前端编译与安全回归测试
npm --prefix apps/desktop ci
npm --prefix apps/desktop run build
npm --prefix apps/desktop run test:security

# 构建 Windows 安装版 (NSIS) 与便携版（产物输出到 dist-release/）
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-desktop-installer.ps1
```

#### 本地联调与 Windows 开机自启服务（支持 UAC 界面控制）

```powershell
# 1. 启动单二进制服务端（信令 9000 + STUN 3478 + 备用中转 3479）
cargo run --release --bin qlink-hub -- --public-host 127.0.0.1

# 2. 启动 Windows 被控端（打印永久 Device ID）
cargo run --release --bin qlink-host-win

# 3. 启动 Windows 控制端（优先免费 LAN/P2P；可选 --forward / --shell / --assist-code）
cargo run --release --bin qlink-viewer-win -- --target QL-XXXX-XXXX-XXXX-XXXX

# 可选：以 SYSTEM 服务安装被控端（支持锁屏与 UAC 弹窗控制，需管理员 PowerShell）
.\scripts\install-host-service.ps1 -HubUrl "wss://your-hub.example.com/ws" -PrivacyScreen
```

#### 自建服务端（Docker / Cloudflare Workers）

- **Docker Compose / 反向代理**：参考 [deploy/.env.example](deploy/.env.example)、[deploy/docker-compose.yml](deploy/docker-compose.yml)、[deploy/Caddyfile](deploy/Caddyfile) 与 [deploy/nginx-qlink-hub.conf](deploy/nginx-qlink-hub.conf)。
- **Cloudflare Workers（零服务器维护）**：在 `deploy/cf-hub` 中配置 `wrangler.toml` 后执行 `npx wrangler deploy`。

</details>

---

本项目基于 [MIT License](LICENSE) 开源。欢迎提交 [Issue](https://github.com/Bireo/Qlink/issues)、[Discussions](https://github.com/Bireo/Qlink/discussions) 或 PR。

---

## 赞赏支持

软件免费开源且无广告。如果它平时帮到了你，可以随心请作者喝杯咖啡，或者在右上角点个 Star。

<div align="center">
  <table>
    <tr>
      <td align="center" width="240">
        <img src="docs/assets/sponsor/wechat.jpg" width="190" alt="微信赞赏码" /><br />
        <sub>微信支付</sub>
      </td>
      <td align="center" width="240">
        <img src="docs/assets/sponsor/alipay.jpg" width="190" alt="支付宝赞赏码" /><br />
        <sub>支付宝</sub>
      </td>
    </tr>
  </table>
</div>
