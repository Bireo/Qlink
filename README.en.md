<div align="center">

<img src="docs/assets/logo.png" width="76" height="76" alt="Qlink Logo" />

# Qlink

An ultra-low-latency, cross-platform remote desktop suite for Windows, Android, and iOS. Built with Rust, QUIC, and adaptive Reed-Solomon FEC — free LAN/P2P direct connections first, mutual Ed25519 end-to-end encryption, MIT open source, and zero ads.

[![Latest Release](https://img.shields.io/github/v/release/Bireo/Qlink?style=flat-square&color=2ea043&label=Latest)](https://github.com/Bireo/Qlink/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue?style=flat-square)](LICENSE)
[![Platform](https://img.shields.io/badge/Windows%20%C2%B7%20Android%20%C2%B7%20iOS-0078D6?style=flat-square)](#download--install)

[简体中文](README.md) | **English**

</div>

---

## What It Does

### 1. Permanent Cryptographic Device IDs & Free-First 4-Tier Connectivity

Each device generates a local Ed25519 keypair on first launch, deriving a permanent `QL-XXXX-XXXX-XXXX-XXXX` identifier. During QUIC TLS 1.3 handshakes, both peers enforce **mutual public-key pinning (E2EE)** so even an optional backup relay cannot decrypt video, audio, or input streams.

A single multiplexed UDP socket handles STUN, UPnP, hole-punch probes, QUIC media, and relay fallback while filtering out virtual adapters (`Wintun`, `Clash`, `Mihomo`, `WireGuard`, `Tailscale`, `ZeroTier`, `WSL`, `Hyper-V`, `VMware`, `Docker`) so LAN sessions stay on physical NICs:

| Priority | Route | Details |
|---|---|---|
| **Tier 0** | Physical LAN Direct (IPv4 / IPv6) | `< 1 ms` local latency, zero relay bandwidth |
| **Tier 1** | Public IPv6 Direct | Traverses IPv4 CGNAT and 4G/5G cellular links directly |
| **Tier 2** | IPv4 STUN + UPnP + NAT-Aware Hole Punching | Supports PRFLX and birthday-attack punching across symmetric NATs |
| **Tier 3** | Self-Hosted Backup Relay (UDP / WebSocket) | Automatic 3.2 s hot-fallback if direct QUIC is blocked; still full E2EE |

Handshakes use **Symmetric Convergence**: the host listens on `endpoint.accept()` concurrently with P2P racing while keeping relay routes pre-armed to eliminate path-split stalls. Signaling uses an `8 s` heartbeat / `20 s` timeout to clear zombie hosts quickly, and reconnecting clients preempt stale sessions in `< 10 ms` to free GPU encoder / DXGI handles immediately.

### 2. Zero-Copy GPU Pipeline & 144Hz Low-Latency Rendering

- **Windows Host**: Captures via DXGI Desktop Duplication straight into VRAM `ID3D11VideoProcessor` (NV12) and hardware H.264 encoders (NVENC / AMF / QSV) using **High Profile (CABAC) + 0 B-frames + Low-Latency** up to native **4K (3840×2160)** and **144 FPS**. Measured 1080p zero-copy GPU encode averages **`3.29 ms/frame`** (`304.3 fps` ceiling).
- **Windows Viewer**: Attaches a D3D11 `IMFDXGIDeviceManager` for **DXVA GPU hardware decoding + VRAM NV12→BGRA conversion** (measured `7.90 ms/frame` at 1080p with live `1080p ↔ 720p` stream resize). Direct2D uses pixel-snapped `NEAREST_NEIGHBOR` on 1:1 native scale and `HIGH_QUALITY_CUBIC` when scaling.
- **Android & iOS Viewers**: Android binds `MediaCodec` zero-copy to `SurfaceView` with a dedicated `MAX_PRIORITY` output thread; iOS uses `AVSampleBufferDisplayLayer` with immediate presentation and on-demand 120Hz ProMotion locking.

### 3. Adaptive RS-FEC Anti-Garble & 0-RTT Mouse Channel

- **Strict Reference-Chain Protection**: Video streams run over QUIC Unreliable Datagrams (RFC 9221) with `reed-solomon-simd` adaptive parity (`1100 B` shard payload) for 0-RTT packet-loss recovery. Whenever a reference frame expires or a `frame_id` gap opens, both sender and receiver enforce a strict `broken_chain` gate that drops orphaned P-frames until a complete IDR arrives, preventing H.264 macroblock garbling across all three platforms.
- **Proactive Low-Bufferbloat Congestion Control**: The sender `Governor` reacts smoothly once queuing delay exceeds `35 ms` (recovering below `18 ms`), paired with a dynamic `≤ 25 ms` non-LAN backlog cap and `1 ms` time-dispersed pacing to prevent router/5G uplink bufferbloat.
- **0-RTT Mouse Datagrams**: Pointer motion travels over 13-byte unreliable QUIC datagrams (`0x23`) to bypass reliable-stream Head-of-Line blocking, while clicks and scroll wheels flush exact coordinates reliably right beforehand.

### 4. Productivity Suite & End-to-End Security Hardening

Multiplexed over the same E2EE QUIC connection:

- **Files & Clipboard**: Resumable BLAKE3-verified file transfer, remote file browsing, and loop-free bidirectional clipboard sync.
- **Terminal, Port Forwarding & Audio**: Persistent ConPTY remote shell, TCP port forwarding (`--forward`), 48kHz stereo WASAPI desktop audio, and remote microphone passthrough.
- **Gaming & Privacy**: ViGEmBus virtual Xbox 360 gamepad with force-feedback rumble, privacy screen, host mute, workstation lock, and LAN Wake-on-LAN.
- **Security Posture**: Third-party assistance uses salted **BLAKE3 challenge-response codes** with brute-force lockout (same-account devices connect frictionlessly). Desktop and Hub enforce Ed25519 anti-replay request signing, rate limiting, PoW challenges, and strict CSP.

### 5. Native Clients & Adaptive Light/Dark Themes

- **Windows Desktop**: Tauri v2 + React/TypeScript control hub + native Win32/Direct2D viewer window with adaptive light/dark tray icons, decoupled FPS/bitrate controls, and custom shortcuts.
- **Android & iOS**: Native Jetpack Compose and SwiftUI (Liquid Glass UI) with pinch-to-zoom, virtual trackpad, tri-modal keyboard, custom game keymaps, and QR login authorization.

---

## Download & Install

Supports **Windows 10 / 11 (x64)**, **Android 8.0+ (arm64-v8a / x86_64)**, and **iOS 16.0+ (arm64)**. All official packages are published on [GitHub Releases](https://github.com/Bireo/Qlink/releases/latest):

- **Windows Installer (NSIS)**: Download `Qlink_*_x64-setup.exe` (bundles Viewer, Host, and local Hub; current-user install without admin prompts; Win32 Job Object cleans up host child processes automatically on exit).
- **Windows Portable ZIP**: Download `Qlink_*_x64-portable.zip`, extract, and launch `Qlink.exe`.
- **Android APK**: Download `Qlink-Android-*.apk` (16KB page-aligned native library, ready to install).
- **iOS IPA (Unsigned)**: Download `Qlink-iOS-*.ipa` and sideload via AltStore / SideStore / Sideloadly or your signing certificate.
- **Checksums**: Every release ships with `SHA256SUMS.txt` and per-platform `.sha256` files.

Device keys and preferences are stored in your local user app-data directory so upgrades never overwrite your permanent Device ID. Issues and feature discussions are welcome on [GitHub Issues](https://github.com/Bireo/Qlink/issues) and [Discussions](https://github.com/Bireo/Qlink/discussions).

---

## Benchmarks & Local Build

<details>
<summary>Measured Benchmarks</summary>

Test machine: AMD Ryzen 9 5900HX (8C/16T), NVIDIA GeForce RTX 3060 Laptop GPU, Windows 11 x64.

| Benchmark | Workload | Measured Result | Notes |
|---|---|---|---|
| 1080p Zero-Copy GPU Encode | `NVIDIA H.264 Encoder MFT` · High Profile CABAC · 30 frames | Avg **`3.29 ms/frame`** (`304.3 fps`) | VRAM VideoProcessor -> NV12 -> HW MFT (`30/30` frames) |
| 1080p DXVA GPU Decode | `Microsoft H264 Video Decoder MFT` (`hw=true`) · 60 frames | Avg **`7.90 ms/frame`** | 40× 1080p + 20× 720p live resize, 0 VRAM leaks, full-range RGB accuracy |
| E2E QUIC + RS-FEC + 0-RTT Mouse | LAN Direct & Backup Relay (10 consecutive runs) | `20/20` passed, `0.68–0.92 s` per run | Handshake, FEC recovery, control stream, cursor, and `0x23` mouse datagram |
| Automated Test Gate | Full Rust `--release` + Desktop security suite | **99 tests passing**, 0 Rust warnings | 87 Rust tests (incl. Hub security & mobile FFI red-team) + 12 Desktop security tests |

</details>

<details>
<summary>Stack, Local Build & Self-Hosting</summary>

#### Workspace Layout

| Crate / Folder | Responsibility |
|---|---|
| `crates/qlink-proto` | Zero-`protoc` `prost` control protocol, 22-byte FEC shard header, and 13-byte `0x23` 0-RTT mouse datagram |
| `crates/qlink-net` | Ed25519 identity, virtual-NIC filtering, RFC 5389 STUN, single-socket mux, 4-tier racing, heartbeat signaling |
| `crates/qlink-media` | `reed-solomon-simd` adaptive FEC (`broken_chain`), proactive `Governor`, bounded queues, batch decode scheduler |
| `crates/qlink-core` | Shared Host/Viewer session engine (Symmetric Convergence, 3.2 s relay hot-fallback, time-dispersed pacing) |
| `crates/qlink-win-codec` | Windows Media Foundation H.264 HW encode/decode (Zero-Copy NVENC/AMF + DXVA) and WASAPI 48kHz audio |
| `crates/qlink-host-win` | Windows Host (DXGI/GDI capture, hardware cursor, `SendInput`, session preemption, multi-stream tools) |
| `crates/qlink-viewer-win` | Windows Direct2D Viewer (`HIGH_QUALITY_CUBIC`, 0-RTT mouse coalescing, toolbar & shortcuts) |
| `crates/qlink-tools` / `crates/qlink-advanced` | ConPTY shell, BLAKE3 file transfer, port forwarding, clipboard, ViGEmBus gamepad, privacy screen, assist auth, WoL |
| `crates/qlink-hub` | Single-binary self-hosted Hub (WSS signaling, accounts, STUN, UDP relay, Ed25519 anti-replay & rate limiting) |
| `crates/qlink-mobile-ffi` | Zero-overhead C-ABI library shared by Android and iOS (`qlink_mobile.h`) |
| `apps/desktop` | Tauri v2 + React/TypeScript Desktop shell & NSIS packaging |
| `mobile/android` & `mobile/ios` | Native Jetpack Compose (`MediaCodec`) and SwiftUI (`AVSampleBufferDisplayLayer`) viewers |
| `deploy/cf-hub` & `deploy/` | Cloudflare Workers Durable Objects hub plus Docker / Caddy / Nginx self-hosting templates |

Third-party dependency licenses are listed in [THIRD_PARTY.md](THIRD_PARTY.md); wire-protocol details are in [docs/protocol.md](docs/protocol.md).

#### Build Locally

Requirements: Windows x64, Rust 1.80+, Node.js 20+, PowerShell 7 (`pwsh`), NSIS 3.x (Android APK and iOS IPA are built automatically via `.github/workflows/release-all.yml`).

```powershell
git clone https://github.com/Bireo/Qlink.git
cd Qlink

# Run full Rust unit & integration suite
cargo test --workspace --release -- --test-threads=1

# Build Desktop frontend & run red-team security tests
npm --prefix apps/desktop ci
npm --prefix apps/desktop run build
npm --prefix apps/desktop run test:security

# Build Windows NSIS installer & Portable bundle into dist-release/
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-desktop-installer.ps1
```

#### Local Smoke Test & Windows Service (UAC Control)

```powershell
# 1. Start self-hosted Hub (signaling 9000 + STUN 3478 + backup relay 3479)
cargo run --release --bin qlink-hub -- --public-host 127.0.0.1

# 2. Start Windows Host (prints permanent Device ID)
cargo run --release --bin qlink-host-win

# 3. Start Windows Viewer
cargo run --release --bin qlink-viewer-win -- --target QL-XXXX-XXXX-XXXX-XXXX

# Optional: Install as a Windows SYSTEM service for Lock Screen & UAC support (Admin PowerShell)
.\scripts\install-host-service.ps1 -HubUrl "wss://your-hub.example.com/ws" -PrivacyScreen
```

#### Self-Hosting (Docker / Cloudflare Workers)

- **Docker / Reverse Proxy**: See [deploy/.env.example](deploy/.env.example), [deploy/docker-compose.yml](deploy/docker-compose.yml), [deploy/Caddyfile](deploy/Caddyfile), and [deploy/nginx-qlink-hub.conf](deploy/nginx-qlink-hub.conf).
- **Cloudflare Workers**: Configure `deploy/cf-hub/wrangler.toml` and run `npx wrangler deploy`.

</details>

---

Licensed under [MIT](LICENSE). Issues, Discussions, and PRs are welcome at [GitHub Issues](https://github.com/Bireo/Qlink/issues) and [Discussions](https://github.com/Bireo/Qlink/discussions).

---

## Support

Qlink is free, open-source, and ad-free. If it helps your workflow, you can buy me a coffee or leave a Star on GitHub.

<div align="center">
  <table>
    <tr>
      <td align="center" width="240">
        <img src="docs/assets/sponsor/wechat.jpg" width="190" alt="WeChat Pay QR" /><br />
        <sub>WeChat Pay</sub>
      </td>
      <td align="center" width="240">
        <img src="docs/assets/sponsor/alipay.jpg" width="190" alt="Alipay QR" /><br />
        <sub>Alipay</sub>
      </td>
    </tr>
  </table>
</div>
