# 第三方组件与许可 (Third-Party Licenses)

Qlink 使用以下开源组件与平台框架，所有 Rust / JS / Kotlin / Swift 依赖均按各自开源协议使用。

## Rust 核心依赖

| 组件 | 许可证 | 用途 |
|---|---|---|
| `quinn` / `rustls` | MIT / Apache-2.0 | QUIC (RFC 9000) 与 Unreliable Datagrams (RFC 9221) 传输层、TLS 1.3 |
| `tokio` / `tokio-tungstenite` | MIT | 异步运行时与 WebSocket 信令客户端 |
| `reed-solomon-simd` | MIT / Apache-2.0 | SIMD 加速自适应前向纠错（RS-FEC） |
| `ed25519-dalek` / `blake3` / `argon2` / `sha2` | MIT / Apache-2.0 / BSD-3-Clause | 永久设备身份签名、请求防重放、加盐协助码与文件哈希校验 |
| `prost` / `bytes` | Apache-2.0 / MIT | 零 `protoc` 依赖的 Protobuf 协议编解码 |
| `axum` / `tower_governor` / `governor` | MIT | 自建 `qlink-hub` HTTP/WS 服务端与 IP 限流 |
| `windows` / `windows-sys` | MIT / Apache-2.0 | DXGI 桌面采集、Direct3D 11、Media Foundation、Direct2D、WASAPI 与 Win32 API |
| `tauri` (v2) | MIT / Apache-2.0 | Windows 桌面控制端外壳与 NSIS 安装包构建 |
| `rcgen` / `if-addrs` / `socket2` / `serde` / `tracing` / `anyhow` | MIT / Apache-2.0 | 自签名证书、网卡枚举、套接字调优、序列化与诊断日志 |

## 桌面端与移动端框架

| 组件 | 许可证 | 用途 |
|---|---|---|
| React / Vite / TypeScript | MIT / Apache-2.0 | Windows 桌面主控台界面 |
| AndroidX Jetpack Compose / CameraX / ML Kit Barcode | Apache-2.0 | Android 控制端原生 UI 与扫码授权 |
| Apple SwiftUI / AVFoundation / CoreMedia | Apple SDK | iOS 控制端原生 UI 与 VideoToolbox 零拷贝硬解 |
| ViGEmBus / `ViGEmClient.dll`（可选外部驱动） | BSD-3-Clause / MIT | 仅在用户本地已安装 ViGEmBus 时按需动态加载，用于虚拟 Xbox 360 手柄 |

各依赖的完整许可证文本可在 https://crates.io、https://www.npmjs.com 与对应上游仓库查看。
