<div align="center">

<picture>
  <source media="(prefers-color-scheme: light)" srcset="./docs/assets/hero-banner-light.png" />
  <source media="(prefers-color-scheme: dark)" srcset="./docs/assets/hero-banner-dark.png" />
  <img src="./docs/assets/hero-banner-dark.png" alt="Qlink — Ultra-Low-Latency Cross-Platform Remote Desktop" width="100%" />
</picture>

<br />
<br />

<p>
  <a href="./README.md"><img src="https://img.shields.io/badge/简体中文-1E293B?style=for-the-badge" alt="简体中文" /></a>
  <a href="./README.en.md"><img src="https://img.shields.io/badge/English-0284C7?style=for-the-badge" alt="English" /></a>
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
  <b>Low-latency cross-platform remote desktop for Windows, macOS, Android &amp; iOS — 4-tier free P2P first · Zero-copy 4K 144Hz GPU pipeline · Mutual Ed25519 E2EE</b>
</p>

<p>
  <a href="https://qlinkapp.top">Website</a> ·
  <a href="#download">Download</a> ·
  <a href="#why-qlink">Why Qlink</a> ·
  <a href="#core-capabilities">Capabilities</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#benchmarks-and-build">Benchmarks &amp; Build</a>
</p>

</div>

---

> [!IMPORTANT]
> **Release & Infrastructure Policy**: Contributors and AI agents must follow [AGENTS.md](AGENTS.md) and [docs/RELEASE_RULES.md](docs/RELEASE_RULES.md). All official installers, checksums, and update manifests are distributed directly via GitHub Releases; the hub handles signaling, STUN, and fallback relay only, with single-binary `qlink-hub` self-hosting supported.

---

## Download

Official builds ship via [GitHub Releases](https://github.com/Bireo/Qlink/releases/latest) with `SHA256SUMS.txt` checksums (website: [qlinkapp.top](https://qlinkapp.top)). Reinstalls and upgrades preserve your permanent device ID and local Ed25519 keys:

| Platform | Artifact | Notes |
| :--- | :--- | :--- |
| **Windows 10 / 11 (x64)** | [`Qlink_*_x64-setup.exe`](https://github.com/Bireo/Qlink/releases/latest) | Non-admin NSIS installer bundling Host, Viewer, and local signaling; Win32 Job Object ensures clean child process teardown |
| **macOS (Universal)** | [`Qlink-macOS-*.dmg`](https://github.com/Bireo/Qlink/releases/latest) | Native Universal binary for Apple Silicon (`arm64`) and Intel (`x86_64`) |
| **Android 8.0+ (ARM64)** | [`Qlink-Android-*.apk`](https://github.com/Bireo/Qlink/releases/latest) | Jetpack Compose + zero-copy `MediaCodec` to `SurfaceView`, 16KB page-aligned |
| **iOS 16.0+ (ARM64)** | [`Qlink-iOS-*.ipa`](https://github.com/Bireo/Qlink/releases/latest) | SwiftUI Liquid Glass + `AVSampleBufferDisplayLayer` 120Hz ProMotion; AltStore/SideStore source provided |
| **Self-Hosted Hub (Linux x64)** | [`qlink-hub-linux-x64`](https://github.com/Bireo/Qlink/releases/latest) | Single static musl binary (WSS signaling + STUN + fallback relay); Docker and Cloudflare Workers templates included |

---

## Why Qlink

| Dimension | Commercial Remote Tools | Qlink (MIT Open Source) |
| :--- | :--- | :--- |
| **Transport & Paywalls** | Free tiers throttle resolution/FPS and route through commercial relays | 4-tier free P2P first (Physical LAN → Public IPv6 → STUN/UPnP punch → fallback relay), no ads or paywalls |
| **End-to-End Encryption** | Closed-source relay boundary with opaque key handling | Local Ed25519 permanent `QL-*` ID + mutual public-key pinning inside QUIC TLS 1.3; relays cannot decrypt traffic |
| **Frame Rate & Input Lag** | 30–60 FPS software encoding or buffered TCP streams | Zero-copy DXGI + NVENC/AMF/QSV up to 4K 144Hz (`3.29 ms/frame` 1080p) + 13-byte 0-RTT mouse datagrams |
| **Packet Loss Resilience** | TCP head-of-line stalls or corrupted P-frame macroblocks | QUIC Unreliable Datagrams + `reed-solomon-simd` adaptive FEC + strict `broken_chain` artifact gate |
| **VPN / Proxy Interference** | Clash / Tailscale / WSL virtual adapters hijack LAN paths | Socket-layer physical NIC filtering and system HTTP proxy bypass keep physical LAN links `< 1 ms` |

---

## Core Capabilities

### 1. Permanent Ed25519 Identity & 4-Tier Free-First Connectivity

Each device generates an Ed25519 keypair locally on first launch to derive an immutable `QL-XXXX-XXXX-XXXX-XXXX` ID, enforced by **mutual public-key pinning** during QUIC TLS 1.3 handshakes. A single UDP socket multiplexes STUN, UPnP, hole-punch probes, QUIC, and fallback relay while filtering virtual adapters (`Wintun`, `Clash`, `Mihomo`, `WireGuard`, `Tailscale`, `ZeroTier`, `WSL`, `Hyper-V`, `VMware`, `Docker`):

| Priority | Link Tier | Details |
| :--- | :--- | :--- |
| **Tier 0** | Physical LAN Direct (IPv4 / IPv6) | `< 1 ms` physical latency, zero relay traffic |
| **Tier 1** | Public IPv6 Direct | Bypasses ISP IPv4 CGNAT and 4G/5G carrier NATs |
| **Tier 2** | IPv4 STUN + UPnP + NAT-Aware Punching | Supports PRFLX and concurrent symmetric-NAT punching |
| **Tier 3** | Self-Hosted Lightweight Relay (UDP / WS) | Hot-switches after `3.2 s` direct timeout while preserving full E2EE |

### 2. Zero-Copy GPU Hardware Pipeline (Up to 4K 144Hz)

- **Windows Host**: Zero-copy DXGI Desktop Duplication → VRAM `ID3D11VideoProcessor` (NV12) → hardware H.264 (NVENC / AMF / QSV, High Profile CABAC, 0 B-frames, Low-Latency). Measured at **`3.29 ms/frame`** for 1080p (`304.3 fps` ceiling).
- **Windows Viewer**: D3D11 `IMFDXGIDeviceManager` **DXVA hardware decode + VRAM NV12→BGRA** (measured **`7.90 ms/frame`** for 1080p with hot `1080p ↔ 720p` switching) and Direct2D pixel-aligned / `HIGH_QUALITY_CUBIC` rendering.
- **Mobile & macOS**: Android Jetpack Compose (`MediaCodec` zero-copy `SurfaceView`), iOS SwiftUI (`AVSampleBufferDisplayLayer` + on-demand 120Hz ProMotion), and native macOS Universal client.

### 3. Adaptive RS-FEC, 0-RTT Mouse & Multi-Stream Tools

- **Low-Bloat Congestion Control & FEC**: QUIC Unreliable Datagrams (RFC 9221) + `reed-solomon-simd` adaptive FEC (0-RTT recovery) + strict `broken_chain` P-frame gating + proactive `Governor` congestion control (`35 ms` queue-delay threshold).
- **13-Byte 0-RTT Mouse Channel**: Pointer motion streams over unreliable datagram `0x23` to avoid head-of-line blocking, with a reliable coordinate flush ahead of clicks and wheel events.
- **Same-Tunnel Tools & Security**: BLAKE3 resumable file transfer, loop-safe bidirectional clipboard, persistent ConPTY terminal, TCP port forwarding (`--forward`), 48kHz WASAPI audio + mic, ViGEmBus Xbox 360 gamepad + rumble, privacy screen, remote lock/mute, Wake-on-LAN, and salted BLAKE3 assist codes.

---

## Architecture

```mermaid
graph LR
    subgraph VIEWER["Cross-Platform Viewers"]
        V_WIN["Windows (Tauri v2 + Direct2D + DXVA)"]
        V_MAC["macOS Universal"]
        V_MOB["Android (Compose) · iOS (SwiftUI)"]
    end

    subgraph NET["Single-Socket 4-Tier Engine (qlink-net + qlink-media)"]
        P2P["Tier 0 LAN · Tier 1 IPv6 · Tier 2 NAT Punch<br/>Ed25519 Mutual Public-Key Pinning E2EE"]
        DAT["QUIC Datagrams (RFC 9221)<br/>RS-FEC Video · 0x23 0-RTT Mouse"]
        STR["QUIC Reliable Streams<br/>Files · ConPTY · Clipboard · Port Forward"]
    end

    subgraph HUB["Lightweight Hub (qlink-hub / CF Workers)"]
        SIG["WSS Signaling · Built-in STUN · Tier 3 Relay"]
    end

    subgraph HOST["Windows Host (qlink-host-win)"]
        CAP["Zero-Copy DXGI · NVENC/AMF/QSV<br/>WASAPI Audio · SendInput · ViGEmBus"]
    end

    V_WIN & V_MAC & V_MOB --> P2P
    P2P --> DAT & STR
    P2P -.->|"Signaling / 3.2s Hot Fallback"| SIG
    DAT & STR --> CAP
```

---

## Benchmarks and Build

<details>
<summary><b>Measured Hardware Benchmarks (Local Measurements, No Estimates)</b></summary>

Testbed: AMD Ryzen 9 5900HX (8C/16T) · NVIDIA GeForce RTX 3060 Laptop GPU · Windows 11 x64.

| Benchmark | Conditions | Measured Result | Notes |
| :--- | :--- | :--- | :--- |
| 1080p Zero-Copy GPU Encode | `NVIDIA H.264 Encoder MFT` · High Profile CABAC · 30 frames | Avg **`3.29 ms/frame`** (`304.3 fps`) | VRAM VideoProcessor NV12, `30/30` zero drops |
| 1080p DXVA GPU Decode | `Microsoft H264 Video Decoder MFT` (`hw=true`) · 60 frames | Avg **`7.90 ms/frame`** | Hot `1080p ↔ 720p` switch, 0 VRAM leaks |
| End-to-End QUIC + RS-FEC + Mouse | LAN Direct &amp; Fallback Relay (10 consecutive runs) | `20/20` passed (`0.68–0.92 s/run`) | Handshake, FEC recovery, control, cursor &amp; `0x23` mouse |
| Automated Verification Gate | Full Rust `--release` + desktop security regressions | **99/99 passed**, 0 release warnings | 87 Rust tests + 12 desktop security tests |

</details>

<details>
<summary><b>Workspace Layout, Local Build &amp; Self-Hosting</b></summary>

#### Workspace Crates

| Crate / Dir | Responsibility |
| :--- | :--- |
| `crates/qlink-proto` | Zero-`protoc` `prost` protocol, 22-byte FEC media header &amp; 13-byte `0x23` 0-RTT mouse packet |
| `crates/qlink-net` | Ed25519 identity, physical NIC filter, RFC 5389 STUN, single-socket mux, 4-tier racing &amp; signaling |
| `crates/qlink-media` | `reed-solomon-simd` adaptive FEC (`broken_chain` gate), proactive `Governor` &amp; batch decode scheduler |
| `crates/qlink-core` | Shared Host/Viewer core SDK (symmetric convergence, 3.2 s hot relay switch, paced bursts) |
| `crates/qlink-win-codec` | Windows Media Foundation zero-copy H.264 codec &amp; WASAPI 48kHz audio |
| `crates/qlink-host-win` / `qlink-viewer-win` | Windows Host engine &amp; Direct2D remote desktop viewer window |
| `crates/qlink-tools` / `qlink-advanced` | ConPTY shell, BLAKE3 file sync, port forward, clipboard, ViGEmBus gamepad, privacy screen, assist code, WoL |
| `crates/qlink-hub` | Single-binary self-hosted hub (WSS signaling, device directory, built-in STUN, fallback relay, rate limit) |
| `crates/qlink-mobile-ffi` | C-ABI core library for Android &amp; iOS (`qlink_mobile.h`) |
| `apps/desktop` · `mobile/` · `deploy/` | Tauri v2 desktop console, Android/iOS native clients, Docker / Caddy / Nginx / Cloudflare Workers templates |

See [THIRD_PARTY.md](THIRD_PARTY.md) and [docs/protocol.md](docs/protocol.md) for licenses and wire details.

#### Build & Self-Host

```powershell
git clone https://github.com/Bireo/Qlink.git
cd Qlink

cargo test --workspace --release -- --test-threads=1
npm --prefix apps/desktop ci && npm --prefix apps/desktop run build && npm --prefix apps/desktop run test:security
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-desktop-installer.ps1
```

```powershell
# Run local hub + host + viewer
cargo run --release --bin qlink-hub -- --public-host 127.0.0.1
cargo run --release --bin qlink-host-win
cargo run --release --bin qlink-viewer-win -- --target QL-XXXX-XXXX-XXXX-XXXX

# Optional: install Host as a Windows SYSTEM service (lock screen & UAC support)
.\scripts\install-host-service.ps1 -HubUrl "wss://your-hub.example.com/ws" -PrivacyScreen
```

- **Docker / Reverse Proxy**: [deploy/.env.example](deploy/.env.example), [deploy/docker-compose.yml](deploy/docker-compose.yml), [deploy/Caddyfile](deploy/Caddyfile), [deploy/nginx-qlink-hub.conf](deploy/nginx-qlink-hub.conf)
- **Cloudflare Workers**: Configure `deploy/cf-hub/wrangler.toml` and run `npx wrangler deploy`.

</details>

---

## Contributing, License, and Sponsor

- Contribution guide: [CONTRIBUTING.md](CONTRIBUTING.md) · Security policy: [SECURITY.md](SECURITY.md) · Code of Conduct: [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)
- License: [MIT License](LICENSE) · [Issues](https://github.com/Bireo/Qlink/issues) · [Discussions](https://github.com/Bireo/Qlink/discussions)

<details>
<summary><b>Sponsor (Free &amp; Open Source Forever)</b></summary>
<br />
<div align="center">
  <table>
    <tr>
      <td align="center" width="240">
        <img src="docs/assets/sponsor/wechat.jpg" width="180" alt="WeChat Pay QR" /><br />
        <sub>WeChat Pay</sub>
      </td>
      <td align="center" width="240">
        <img src="docs/assets/sponsor/alipay.jpg" width="180" alt="Alipay QR" /><br />
        <sub>Alipay</sub>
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
