# Qlink 通信与传输协议规范 (v1)

## 1. 单 UDP Socket 首字节多路复用表 (`qlink-net/src/mux.rs`)

RFC 9000 规定所有 QUIC v1 报文的 Fixed Bit (`0x40`) 恒为 1，因此首字节高两位为 `00`（`0x00..=0x3F`）与 QUIC 报文 100% 数学正交：

| 首字节 | 协议类型 | 结构说明 |
| :--- | :--- | :--- |
| `0x00` / `0x01` + `0x2112A442` | **RFC 5389 STUN** | 标准 Binding Request / Response（支持 IPv4 & IPv6 `XOR-MAPPED-ADDRESS`） |
| `0x02` | **Qlink P2P Probe** | `[0x02 \| kind(1: 0x01=PING, 0x02=PONG) \| nonce(8) \| blake3_mac(16)]`（26 字节） |
| `0x03` | **Qlink Relay Envelope** | `[0x03 \| session_token(16) \| quic_payload(...)]`（仅 17 字节开销；17 字节空包为中转注册包） |
| 其他 (`(b0 & 0x40) != 0`) | **QUIC v1 (RFC 9000)** | 直交 `quinn::Endpoint`，TLS 1.3 双向 Ed25519 公钥钉扎 E2EE |

## 2. QUIC Unreliable Datagram 媒体头 (`qlink-proto/src/media.rs`)

### 2.1 视频 RS-FEC 分片头（固定 22 字节）
- `[0]` `kind = 0x10`
- `[1]` `codec` (`1=H.264, 2=H.265, 3=AV1, 4=RawBgra`)
- `[2]` `flags` (`bit0 = keyframe`, `bit1 = new_frame`)
- `[3]` `display_index`
- `[4..8]` `frame_id` (`u32 BE`)
- `[8..12]` `rtp_ts_90k` (`u32 BE`, 90kHz 真实单调时钟)
- `[12..14]` `shard_index` (`u16 BE`, `0..K-1` 数据分片，`K..K+M-1` RS-FEC 校验分片)
- `[14..16]` `data_shards (K)` (`u16 BE`)
- `[16..18]` `parity_shards (M)` (`u16 BE`, 动态 0%~35%)
- `[18..22]` `frame_byte_len` (`u32 BE`, 还原后截断对齐填充字节)
- `[22..]` 分片载荷（偶数长度 ≤ 1140 字节，整包 ≤ 1162 字节 < 1200B MTU）

### 2.2 音频头（固定 9 字节）
- `[0]` `kind` (`0x20` = Opus, `0x21` = 48kHz 双声道自包含 IMA-ADPCM 桌面音频, `0x22` = 48kHz 双声道自包含 IMA-ADPCM 双向远程麦克风)
- `[1..5]` `seq` (`u32 BE`)
- `[5..9]` `timestamp_48k` (`u32 BE`)
- `[9..]` 20ms 音频帧（IMA-ADPCM 968 字节，整包 977 字节 < 1200B MTU，每包独立携带预测状态、丢包不扩散）

## 3. QUIC Stream 业务分层
- **Bi-Stream 0（高优控制流）**：4 字节 `u32 BE` 长度前缀 + `ControlMessage` Protobuf（`Hello`、`CaptureConfig`、`InputEvent`、`GamepadRumble`、`CursorShape`、`TelemetryFeedback`、`RequestIdr`、`ClipboardSync` [tag 17，BLAKE3 防回环]、`AuthChallenge`/`AuthResponse` [tag 18/19，加盐 BLAKE3 零明文挑战-响应协助码]、`HostCommand`/`HostStatus` [tag 20/21，锁屏/隐私屏/被控端静音/中继 WoL 唤醒]）。
- **Bi-Stream 1+（Phase 3 多流效率套件，`crates/qlink-tools`）**：首字节区分业务类型，完全不阻塞控制流与视频/音频 Datagram：
  - `0x01` **TCP 端口映射 / 内网穿透**：`[0x01 | u16 BE host_len | UTF-8 host | u16 BE port]` → Host 回复 `0x00` 后进入零额外封装 `copy_bidirectional`，每条本地 TCP 连接映射 1 条独立 QUIC Bi-Stream，天然享有原生背压与流控。
  - `0x02` **持久化远程终端 (`ConPTY` / Pipe)**：`[1B op | 4B BE len | payload]` 帧协议（`ATTACH/INPUT/RESIZE/DETACH/KILL` ↔ `ATTACHED/SCROLLBACK/OUTPUT/EXITED/ERROR`）；Host 守护级 `TerminalRegistry` 维护 256 KiB 环形回放缓冲，断线不杀进程、重连即时回放历史输出。
  - `0x03` **断点续传文件传输 & 目录浏览**：`[4B BE len | JSON FileRequest]`（`ListDir`/`Stat`/`Download`/`Upload`）+ 64 KiB 分块原始字节流 + BLAKE3 前缀校验断点续传与完整性核验，支持可选 `file_root` 沙箱防路径穿越。
