//! Compact fixed-size binary headers for QUIC Unreliable Datagrams (Video + FEC & Audio).
//!
//! Zero Protobuf overhead on the hot media path so every byte counts under the 1200-byte MTU.

use bytes::{Buf, BufMut, Bytes, BytesMut};

/// Media datagram kind tag (first byte inside a QUIC Datagram).
pub const MEDIA_VIDEO_SHARD: u8 = 0x10;
/// v2.2 Video FEC shard datagram with 10us segmented telemetry & extended capability flags (28B header).
pub const MEDIA_VIDEO_SHARD_V2: u8 = 0x11;
/// 48kHz stereo Opus audio (~96 kbps, ~240B per 20ms frame with in-band FEC; negotiated via `Hello.supports_opus_audio`).
pub const MEDIA_AUDIO_OPUS: u8 = 0x20;
/// 48kHz stereo IMA-ADPCM (4:1 compression, self-contained 20ms frame = 968B < 1200B MTU; legacy fallback).
pub const MEDIA_AUDIO_ADPCM: u8 = 0x21;
/// Viewer -> Host bidirectional remote microphone (48kHz stereo IMA-ADPCM, 20ms = 968B).
pub const MEDIA_MIC_ADPCM: u8 = 0x22;
/// Viewer -> Host 0-RTT unreliable absolute mouse position datagram (13 bytes, zero HOL blocking).
pub const MEDIA_INPUT_MOUSE_ABS: u8 = 0x23;
/// Viewer -> Host selective shard NACK datagram (14 bytes, Phase 2.1 time-budget gated hybrid NACK).
pub const MEDIA_NACK_SHARDS: u8 = 0x24;
/// Viewer -> Host 0-RTT unreliable relative mouse delta datagram (13 bytes, RawInput FPS/3D lock).
pub const MEDIA_INPUT_MOUSE_REL: u8 = 0x25;
/// Viewer -> Host 0-RTT unreliable sub-detent wheel datagram (9 bytes, raw i16 WHEEL_DELTA).
pub const MEDIA_INPUT_WHEEL: u8 = 0x26;
/// Viewer -> Host 0-RTT companion datagram for discrete key / mouse-button events (14 bytes, ordered via input_seq).
pub const MEDIA_INPUT_DISCRETE: u8 = 0x27;
/// 0-RTT XOR-parity FEC datagram covering a group of 4 consecutive `MEDIA_AUDIO_OPUS` packets.
pub const MEDIA_AUDIO_OPUS_FEC: u8 = 0x28;
/// 0-RTT N+1 XOR-parity FEC datagram covering 2 consecutive `MEDIA_AUDIO_ADPCM` packets (984B < 1157B MTU).
pub const MEDIA_AUDIO_ADPCM_FEC: u8 = 0x29;

/// Flags for `VideoShardHeader` (`0x10` uses bits 0..1; `0x11` additionally uses bits 2..5).
pub const FLAG_KEYFRAME: u8 = 0x01;
pub const FLAG_NEW_FRAME: u8 = 0x02;
/// BT.709 Full Range (0..255) instead of BT.709 Studio Range (16..235).
pub const FLAG_BT709_FULL: u8 = 0x04;
/// True 4:4:4 chroma subsampling.
pub const FLAG_CHROMA_444: u8 = 0x08;
/// Intra-refresh slice encoded.
pub const FLAG_INTRA_REFRESH: u8 = 0x10;
/// Host omitted cursor from the video frame; Viewer must render native HW cursor passthrough.
pub const FLAG_CURSOR_OMITTED: u8 = 0x20;

/// Fixed 22-byte v1 header carried by `0x10` Video FEC shard datagrams (100% mobile-compatible):
/// `[0] kind (0x10)`
/// `[1] codec (VideoCodec as u8)`
/// `[2] flags (bit0=keyframe, bit1=new_frame)`
/// `[3] display_index`
/// `[4..8] frame_id (u32 BE)`
/// `[8..12] rtp_ts_90k (u32 BE)`
/// `[12..14] shard_index (u16 BE)` (0..data_shards are data, data_shards..data+parity are FEC parity)
/// `[14..16] data_shards (u16 BE)`
/// `[16..18] parity_shards (u16 BE)`
/// `[18..22] frame_byte_len (u32 BE)`
pub const VIDEO_SHARD_HEADER_LEN: usize = 22;

/// Fixed 32-byte v2 header carried by `0x11` Video FEC shard datagrams:
/// `[0..22]` identical layout with `kind = 0x11` and extended `flags` (bits 2..5)
/// `[22..24] cap_delta_10us (u16 BE)` — capture latency in 10us steps (`0..655.35ms`, zero 65.5ms overflow)
/// `[24..26] enc_delta_10us (u16 BE)` — convert+encode latency in 10us steps (`0..655.35ms`)
/// `[26..28] send_ts_ms_low (u16 BE)` — host monotonic send clock mod 65536ms (for skew-safe jitter filter)
/// `[28..32] session_clock_us (u32 BE)` — host monotonic `SessionClock` microsecond timestamp for A/V lock
pub const VIDEO_SHARD_V2_HEADER_LEN: usize = 32;

/// Converts microseconds to saturating 10us steps (`0..=65535`, covering `0..655.35ms`).
#[inline]
pub fn us_to_10us(us: u64) -> u16 {
    (us / 10).min(u16::MAX as u64) as u16
}

/// Converts 10us steps back to milliseconds.
#[inline]
pub fn steps_10us_to_ms(steps: u16) -> f32 {
    steps as f32 * 0.01
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoShardHeader {
    pub codec: u8,
    pub flags: u8,
    pub display_index: u8,
    pub frame_id: u32,
    pub rtp_ts_90k: u32,
    pub shard_index: u16,
    pub data_shards: u16,
    pub parity_shards: u16,
    pub frame_byte_len: u32,
    /// True if decoded from or intended for `0x11` (v2) wire framing.
    pub protocol_v2: bool,
    /// Capture latency in 10us steps (`0..655.35ms`).
    pub cap_delta_10us: u16,
    /// Convert + encode latency in 10us steps (`0..655.35ms`).
    pub enc_delta_10us: u16,
    /// Host monotonic send timestamp mod 65536ms.
    pub send_ts_ms_low: u16,
    /// Host monotonic `SessionClock` microsecond timestamp (mod 2^32 us ≈ 71.5 min) for A/V sync.
    pub session_clock_us: u32,
}

impl VideoShardHeader {
    /// Encodes v2.0 32-byte `0x11` wire header (v1 `0x10` removed in v2.0 clean break).
    pub fn encode(&self, payload: &[u8]) -> Bytes {
        self.encode_v2(payload)
    }

    /// Encodes 32-byte `0x11` v2 wire header with 10us segmented telemetry, full flag byte, and `session_clock_us`.
    pub fn encode_v2(&self, payload: &[u8]) -> Bytes {
        let mut buf = BytesMut::with_capacity(VIDEO_SHARD_V2_HEADER_LEN + payload.len());
        buf.put_u8(MEDIA_VIDEO_SHARD_V2);
        buf.put_u8(self.codec);
        buf.put_u8(self.flags);
        buf.put_u8(self.display_index);
        buf.put_u32(self.frame_id);
        buf.put_u32(self.rtp_ts_90k);
        buf.put_u16(self.shard_index);
        buf.put_u16(self.data_shards);
        buf.put_u16(self.parity_shards);
        buf.put_u32(self.frame_byte_len);
        buf.put_u16(self.cap_delta_10us);
        buf.put_u16(self.enc_delta_10us);
        buf.put_u16(self.send_ts_ms_low);
        buf.put_u32(self.session_clock_us);
        buf.put_slice(payload);
        buf.freeze()
    }

    /// Encodes using unified v2 `0x11` wire framing.
    pub fn encode_auto(&self, payload: &[u8]) -> Bytes {
        self.encode_v2(payload)
    }

    pub fn decode(mut data: Bytes) -> Option<(Self, Bytes)> {
        if data.len() < VIDEO_SHARD_V2_HEADER_LEN || data[0] != MEDIA_VIDEO_SHARD_V2 {
            return None;
        }
        let _kind = data.get_u8();
        let codec = data.get_u8();
        let flags = data.get_u8();
        let display_index = data.get_u8();
        let frame_id = data.get_u32();
        let rtp_ts_90k = data.get_u32();
        let shard_index = data.get_u16();
        let data_shards = data.get_u16();
        let parity_shards = data.get_u16();
        let frame_byte_len = data.get_u32();
        let cap_delta_10us = data.get_u16();
        let enc_delta_10us = data.get_u16();
        let send_ts_ms_low = data.get_u16();
        let session_clock_us = data.get_u32();
        Some((
            Self {
                codec,
                flags,
                display_index,
                frame_id,
                rtp_ts_90k,
                shard_index,
                data_shards,
                parity_shards,
                frame_byte_len,
                protocol_v2: true,
                cap_delta_10us,
                enc_delta_10us,
                send_ts_ms_low,
                session_clock_us,
            },
            data,
        ))
    }

    pub fn is_keyframe(&self) -> bool {
        self.flags & FLAG_KEYFRAME != 0
    }

    pub fn is_cursor_omitted(&self) -> bool {
        self.flags & FLAG_CURSOR_OMITTED != 0
    }

    pub fn is_bt709_full(&self) -> bool {
        self.flags & FLAG_BT709_FULL != 0
    }
}

/// Fixed 9-byte header for audio datagrams:
/// `[0] kind (0x20=Opus, 0x21=IMA-ADPCM 48k stereo) | [1..5] seq (u32 BE) | [5..9] timestamp_48k (u32 BE)`
pub const AUDIO_HEADER_LEN: usize = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioPacketHeader {
    pub kind: u8,
    pub seq: u32,
    pub timestamp_48k: u32,
}

impl AudioPacketHeader {
    pub fn encode(&self, payload: &[u8]) -> Bytes {
        let mut buf = BytesMut::with_capacity(AUDIO_HEADER_LEN + payload.len());
        buf.put_u8(self.kind);
        buf.put_u32(self.seq);
        buf.put_u32(self.timestamp_48k);
        buf.put_slice(payload);
        buf.freeze()
    }

    pub fn decode(mut data: Bytes) -> Option<(Self, Bytes)> {
        if data.len() < AUDIO_HEADER_LEN
            || (data[0] != MEDIA_AUDIO_OPUS
                && data[0] != MEDIA_AUDIO_ADPCM
                && data[0] != MEDIA_MIC_ADPCM
                && data[0] != MEDIA_AUDIO_OPUS_FEC
                && data[0] != MEDIA_AUDIO_ADPCM_FEC)
        {
            return None;
        }
        let kind = data.get_u8();
        let seq = data.get_u32();
        let timestamp_48k = data.get_u32();
        Some((
            Self {
                kind,
                seq,
                timestamp_48k,
            },
            data,
        ))
    }
}

/// Fixed 13-byte 0-RTT unreliable absolute mouse datagram:
/// `[0] kind (0x23) | [1..5] seq (u32 BE) | [5..9] x (f32 BE, 0..=1) | [9..13] y (f32 BE, 0..=1)`
///
/// Decouples high-frequency mouse motion (120–1000Hz) from the reliable ordered QUIC control stream
/// so a single lost packet over cross-network P2P/5G NEVER head-of-line blocks clicks, keys, or IDR.
pub const FAST_MOUSE_LEN: usize = 13;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FastMouseDatagram {
    pub seq: u32,
    pub x: f32,
    pub y: f32,
}

impl FastMouseDatagram {
    pub fn encode(&self) -> Bytes {
        let mut buf = BytesMut::with_capacity(FAST_MOUSE_LEN);
        buf.put_u8(MEDIA_INPUT_MOUSE_ABS);
        buf.put_u32(self.seq);
        buf.put_f32(self.x.clamp(0.0, 1.0));
        buf.put_f32(self.y.clamp(0.0, 1.0));
        buf.freeze()
    }

    pub fn decode(mut data: Bytes) -> Option<Self> {
        if data.len() != FAST_MOUSE_LEN || data[0] != MEDIA_INPUT_MOUSE_ABS {
            return None;
        }
        let _kind = data.get_u8();
        let seq = data.get_u32();
        let x = data.get_f32();
        let y = data.get_f32();
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        Some(Self {
            seq,
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
        })
    }
}

/// Fixed 13-byte 0-RTT unreliable relative mouse delta datagram (RawInput FPS / 3D mouse lock):
/// `[0] kind (0x25) | [1..5] seq (u32 BE) | [5..9] dx (i32 BE) | [9..13] dy (i32 BE)`
pub const FAST_MOUSE_REL_LEN: usize = 13;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FastMouseRelDatagram {
    pub seq: u32,
    pub dx: i32,
    pub dy: i32,
}

impl FastMouseRelDatagram {
    pub fn encode(&self) -> Bytes {
        let mut buf = BytesMut::with_capacity(FAST_MOUSE_REL_LEN);
        buf.put_u8(MEDIA_INPUT_MOUSE_REL);
        buf.put_u32(self.seq);
        buf.put_i32(self.dx);
        buf.put_i32(self.dy);
        buf.freeze()
    }

    pub fn decode(mut data: Bytes) -> Option<Self> {
        if data.len() != FAST_MOUSE_REL_LEN || data[0] != MEDIA_INPUT_MOUSE_REL {
            return None;
        }
        let _kind = data.get_u8();
        let seq = data.get_u32();
        let dx = data.get_i32();
        let dy = data.get_i32();
        // Guard against absurd spoofed deltas
        if dx.abs() > 32767 || dy.abs() > 32767 {
            return None;
        }
        Some(Self { seq, dx, dy })
    }
}

/// Fixed 9-byte 0-RTT unreliable sub-detent wheel datagram (preserves raw i16 WHEEL_DELTA for trackpads):
/// `[0] kind (0x26) | [1..5] seq (u32 BE) | [5..7] dx (i16 BE) | [7..9] dy (i16 BE)`
pub const FAST_WHEEL_LEN: usize = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FastWheelDatagram {
    pub seq: u32,
    pub dx: i16,
    pub dy: i16,
}

impl FastWheelDatagram {
    pub fn encode(&self) -> Bytes {
        let mut buf = BytesMut::with_capacity(FAST_WHEEL_LEN);
        buf.put_u8(MEDIA_INPUT_WHEEL);
        buf.put_u32(self.seq);
        buf.put_i16(self.dx);
        buf.put_i16(self.dy);
        buf.freeze()
    }

    pub fn decode(mut data: Bytes) -> Option<Self> {
        if data.len() != FAST_WHEEL_LEN || data[0] != MEDIA_INPUT_WHEEL {
            return None;
        }
        let _kind = data.get_u8();
        let seq = data.get_u32();
        let dx = data.get_i16();
        let dy = data.get_i16();
        Some(Self { seq, dx, dy })
    }
}

/// Fixed 14-byte 0-RTT companion datagram for discrete key / mouse-button events:
/// `[0] kind (0x27) | [1..5] input_seq (u32 BE) | [5] ev_type (1=Key, 2=MouseButton) |`
/// `[6] flags (bit0=pressed, bit1=extended) | [7..11] code (u32 BE) | [11..13] scan_code (u16 BE) | [13] reserved`
///
/// Sent alongside the reliable `Bi-Stream 2 (+10)` copy; Host's strictly ordered `input_seq`
/// deduplication window injects in 0-RTT when contiguous and falls back to the reliable stream
/// without ever reordering or duplicating!
pub const FAST_DISCRETE_INPUT_LEN: usize = 14;
pub const DISCRETE_KIND_KEY: u8 = 1;
pub const DISCRETE_KIND_MOUSE_BUTTON: u8 = 2;
pub const DISCRETE_FLAG_PRESSED: u8 = 0x01;
pub const DISCRETE_FLAG_EXTENDED: u8 = 0x02;
/// Bit2: datagram carries 8 trailing bytes of causal normalized `(x: f32 BE, y: f32 BE)` click coordinates
/// so 0-RTT `0x27` mouse clicks never overtake reliable `MouseAbs` and click at a stale position.
pub const DISCRETE_FLAG_HAS_POS: u8 = 0x04;
pub const FAST_DISCRETE_INPUT_WITH_POS_LEN: usize = FAST_DISCRETE_INPUT_LEN + 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FastDiscreteInputDatagram {
    pub input_seq: u32,
    pub ev_type: u8,
    pub pressed: bool,
    pub extended: bool,
    pub code: u32,
    pub scan_code: u16,
    pub pos: Option<(f32, f32)>,
}

impl FastDiscreteInputDatagram {
    pub fn key(input_seq: u32, vk_code: u32, scan_code: u16, pressed: bool, extended: bool) -> Self {
        Self {
            input_seq,
            ev_type: DISCRETE_KIND_KEY,
            pressed,
            extended,
            code: vk_code,
            scan_code,
            pos: None,
        }
    }

    pub fn mouse_button(input_seq: u32, button: u32, pressed: bool) -> Self {
        Self::mouse_button_at(input_seq, button, pressed, None)
    }

    pub fn mouse_button_at(
        input_seq: u32,
        button: u32,
        pressed: bool,
        pos: Option<(f32, f32)>,
    ) -> Self {
        let valid_pos = pos.filter(|(x, y)| x.is_finite() && y.is_finite());
        Self {
            input_seq,
            ev_type: DISCRETE_KIND_MOUSE_BUTTON,
            pressed,
            extended: false,
            code: button,
            scan_code: 0,
            pos: valid_pos,
        }
    }

    pub fn encode(&self) -> Bytes {
        let valid_pos = self.pos.filter(|(x, y)| x.is_finite() && y.is_finite());
        let cap = if valid_pos.is_some() {
            FAST_DISCRETE_INPUT_WITH_POS_LEN
        } else {
            FAST_DISCRETE_INPUT_LEN
        };
        let mut buf = BytesMut::with_capacity(cap);
        let flags = (if self.pressed { DISCRETE_FLAG_PRESSED } else { 0 })
            | (if self.extended { DISCRETE_FLAG_EXTENDED } else { 0 })
            | (if valid_pos.is_some() { DISCRETE_FLAG_HAS_POS } else { 0 });
        buf.put_u8(MEDIA_INPUT_DISCRETE);
        buf.put_u32(self.input_seq);
        buf.put_u8(self.ev_type);
        buf.put_u8(flags);
        buf.put_u32(self.code);
        buf.put_u16(self.scan_code);
        buf.put_u8(0);
        if let Some((x, y)) = valid_pos {
            buf.put_f32(x.clamp(0.0, 1.0));
            buf.put_f32(y.clamp(0.0, 1.0));
        }
        buf.freeze()
    }

    pub fn decode(mut data: Bytes) -> Option<Self> {
        if (data.len() != FAST_DISCRETE_INPUT_LEN && data.len() != FAST_DISCRETE_INPUT_WITH_POS_LEN)
            || data[0] != MEDIA_INPUT_DISCRETE
        {
            return None;
        }
        let _kind = data.get_u8();
        let input_seq = data.get_u32();
        let ev_type = data.get_u8();
        if ev_type != DISCRETE_KIND_KEY && ev_type != DISCRETE_KIND_MOUSE_BUTTON {
            return None;
        }
        if input_seq == 0 {
            return None;
        }
        let flags = data.get_u8();
        let has_pos = (flags & DISCRETE_FLAG_HAS_POS) != 0;
        let expected_remaining = if has_pos { 7 + 8 } else { 7 };
        if data.remaining() != expected_remaining {
            return None;
        }
        let code = data.get_u32();
        let scan_code = data.get_u16();
        let _reserved = data.get_u8();
        let pos = if has_pos {
            let x = data.get_f32();
            let y = data.get_f32();
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            Some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)))
        } else {
            None
        };
        Some(Self {
            input_seq,
            ev_type,
            pressed: (flags & DISCRETE_FLAG_PRESSED) != 0,
            extended: (flags & DISCRETE_FLAG_EXTENDED) != 0,
            code,
            scan_code,
            pos,
        })
    }
}

/// Phase 2.1: Compact 14-byte selective shard NACK datagram (`0x24`).
///
/// Layout (14 bytes total):
/// `[0]      kind (0x24)`
/// `[1..5]   frame_id (u32 BE)`
/// `[5..7]   base_shard (u16 BE)` — lowest missing shard index in this bitmap
/// `[7..13]  missing_mask_48 (6 bytes BE)` — bit `i` (0..48) set means shard `base_shard + i` is missing
/// `[13]     flags (bit0 = keyframe, bit1 = invalidate_ltr)`
pub const NACK_SHARDS_LEN: usize = 14;
pub const NACK_FLAG_KEYFRAME: u8 = 0x01;
/// Node B3：置位表示携带受污染坏帧 `frame_id` 的 LTR 参考帧失效指令（无需 shard 位图）。
pub const NACK_FLAG_INVALIDATE_LTR: u8 = 0x02;
const NACK_MASK_48_BITS: u64 = (1u64 << 48) - 1;

/// Node B3：实时读取 `QLINK_DISABLE_LTR` Kill-Switch（严禁使用 `OnceLock`/`LazyLock` 进程级缓存）。
/// 当环境变量为 `"1"` / `"true"` / `"on"`（忽略大小写）时返回 `true`。
#[inline]
pub fn is_ltr_disabled() -> bool {
    std::env::var("QLINK_DISABLE_LTR")
        .ok()
        .is_some_and(|v| {
            let s = v.trim();
            s == "1" || s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("on")
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NackShardsDatagram {
    pub frame_id: u32,
    pub base_shard: u16,
    /// Lower 48 bits encode missing shards relative to `base_shard`.
    pub missing_mask_48: u64,
    pub flags: u8,
}

impl NackShardsDatagram {
    pub fn is_keyframe(&self) -> bool {
        (self.flags & NACK_FLAG_KEYFRAME) != 0
    }

    /// Node B3：判断是否为 `0x24` LTR 参考帧失效指令。
    pub fn is_ltr_invalidate(&self) -> bool {
        (self.flags & NACK_FLAG_INVALIDATE_LTR) != 0
    }

    /// Node B3：构造 14B `0x24` LTR 参考帧失效请求（`base_shard = 0, missing_mask_48 = 0, flags = 0x02`）。
    pub fn for_ltr_invalidate(frame_id: u32) -> Self {
        Self {
            frame_id,
            base_shard: 0,
            missing_mask_48: 0,
            flags: NACK_FLAG_INVALIDATE_LTR,
        }
    }

    /// Builds a `NackShardsDatagram` from sorted or unsorted missing shard indices (covers up to 48-shard span).
    pub fn from_missing_indices(frame_id: u32, is_keyframe: bool, missing: &[u16]) -> Option<Self> {
        let base_shard = *missing.iter().min()?;
        let mut mask = 0u64;
        for &idx in missing {
            let delta = idx.saturating_sub(base_shard) as u32;
            if delta < 48 {
                mask |= 1u64 << delta;
            }
        }
        if mask == 0 {
            return None;
        }
        Some(Self {
            frame_id,
            base_shard,
            missing_mask_48: mask,
            flags: if is_keyframe { NACK_FLAG_KEYFRAME } else { 0 },
        })
    }

    /// Expands the 48-bit bitmap into concrete missing shard indices.
    pub fn missing_indices(&self) -> Vec<u16> {
        let mut out = Vec::new();
        let mut mask = self.missing_mask_48 & NACK_MASK_48_BITS;
        while mask != 0 {
            let bit = mask.trailing_zeros() as u16;
            if let Some(idx) = self.base_shard.checked_add(bit) {
                out.push(idx);
            }
            mask &= mask - 1;
        }
        out
    }

    pub fn encode(&self) -> Bytes {
        let mask = self.missing_mask_48 & NACK_MASK_48_BITS;
        let mask_be = mask.to_be_bytes();
        let mut buf = BytesMut::with_capacity(NACK_SHARDS_LEN);
        buf.put_u8(MEDIA_NACK_SHARDS);
        buf.put_u32(self.frame_id);
        buf.put_u16(self.base_shard);
        // Put lower 6 bytes (48 bits) in big-endian order.
        buf.put_slice(&mask_be[2..8]);
        buf.put_u8(self.flags);
        buf.freeze()
    }

    pub fn decode(mut data: Bytes) -> Option<Self> {
        if data.len() != NACK_SHARDS_LEN || data[0] != MEDIA_NACK_SHARDS {
            return None;
        }
        let _kind = data.get_u8();
        let frame_id = data.get_u32();
        let base_shard = data.get_u16();
        let mut mask_be = [0u8; 8];
        data.copy_to_slice(&mut mask_be[2..8]);
        let missing_mask_48 = u64::from_be_bytes(mask_be);
        let flags = data.get_u8();
        if missing_mask_48 == 0 && (flags & NACK_FLAG_INVALIDATE_LTR) == 0 {
            return None;
        }
        Some(Self {
            frame_id,
            base_shard,
            missing_mask_48,
            flags,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_mouse_datagram_roundtrip_and_nan_rejection() {
        let pkt = FastMouseDatagram {
            seq: 42,
            x: 0.375,
            y: 0.8125,
        };
        let encoded = pkt.encode();
        assert_eq!(encoded.len(), FAST_MOUSE_LEN);
        assert_eq!(FastMouseDatagram::decode(encoded), Some(pkt));

        // Red-Team: NaN / Inf payload must be rejected cleanly
        let mut bad = BytesMut::with_capacity(FAST_MOUSE_LEN);
        bad.put_u8(MEDIA_INPUT_MOUSE_ABS);
        bad.put_u32(1);
        bad.put_f32(f32::NAN);
        bad.put_f32(0.5);
        assert!(FastMouseDatagram::decode(bad.freeze()).is_none());
    }

    #[test]
    fn video_shard_v2_only_header_and_10us_range() {
        // Legacy v1 (0x10) wire packets must be rejected cleanly in v2.0.
        let legacy_v1 = Bytes::from(vec![MEDIA_VIDEO_SHARD; VIDEO_SHARD_HEADER_LEN + 4]);
        assert!(VideoShardHeader::decode(legacy_v1).is_none());

        // v2 (0x11) must be exactly 28B and cover >65.5ms without u16 us overflow (R5!)
        let cap_120ms = us_to_10us(120_340); // 120.34ms -> 12034
        let enc_250ms = us_to_10us(250_000); // 250.00ms -> 25000
        let h_v2 = VideoShardHeader {
            codec: 1,
            flags: FLAG_KEYFRAME | FLAG_NEW_FRAME | FLAG_CURSOR_OMITTED | FLAG_BT709_FULL,
            display_index: 0,
            frame_id: 77,
            rtp_ts_90k: 90000,
            shard_index: 2,
            data_shards: 5,
            parity_shards: 2,
            frame_byte_len: 5000,
            protocol_v2: true,
            cap_delta_10us: cap_120ms,
            enc_delta_10us: enc_250ms,
            send_ts_ms_low: 65531,
            session_clock_us: 1_234_567,
        };
        let wire_v2 = h_v2.encode_v2(b"wxyz");
        assert_eq!(wire_v2.len(), VIDEO_SHARD_V2_HEADER_LEN + 4);
        assert_eq!(wire_v2[0], MEDIA_VIDEO_SHARD_V2);
        let (dec_v2, pl_v2) = VideoShardHeader::decode(wire_v2).unwrap();
        assert!(dec_v2.protocol_v2);
        assert!(dec_v2.is_cursor_omitted());
        assert!(dec_v2.is_bt709_full());
        assert_eq!(dec_v2.cap_delta_10us, 12034);
        assert_eq!(dec_v2.enc_delta_10us, 25000);
        assert_eq!(dec_v2.send_ts_ms_low, 65531);
        assert_eq!(dec_v2.session_clock_us, 1_234_567);
        assert!((steps_10us_to_ms(dec_v2.cap_delta_10us) - 120.34).abs() < 0.02);
        assert_eq!(&pl_v2[..], b"wxyz");

        // Truncated 0x11 (22..27 bytes) must be rejected cleanly
        let short_v2 = Bytes::from(vec![MEDIA_VIDEO_SHARD_V2; 25]);
        assert!(VideoShardHeader::decode(short_v2).is_none());
    }

    #[test]
    fn fast_v2_input_datagrams_roundtrip_and_bounds() {
        let rel = FastMouseRelDatagram { seq: 9, dx: -45, dy: 120 };
        assert_eq!(FastMouseRelDatagram::decode(rel.encode()), Some(rel));
        let bad_rel = FastMouseRelDatagram { seq: 10, dx: 999_999, dy: 0 };
        assert!(FastMouseRelDatagram::decode(bad_rel.encode()).is_none());

        // Trackpad sub-detent wheel (-17 vertical, +7 horizontal) preserved losslessly
        let wh = FastWheelDatagram { seq: 11, dx: 7, dy: -17 };
        assert_eq!(FastWheelDatagram::decode(wh.encode()), Some(wh));

        let dk = FastDiscreteInputDatagram::key(101, 0x26, 0x48, true, true);
        let dec_dk = FastDiscreteInputDatagram::decode(dk.encode()).unwrap();
        assert_eq!(dec_dk, dk);

        let db = FastDiscreteInputDatagram::mouse_button(102, 1, false);
        let dec_db = FastDiscreteInputDatagram::decode(db.encode()).unwrap();
        assert_eq!(dec_db, db);
        assert_eq!(dec_db.pos, None);

        let db_pos = FastDiscreteInputDatagram::mouse_button_at(103, 1, true, Some((0.25, 0.75)));
        let raw_pos = db_pos.encode();
        assert_eq!(raw_pos.len(), FAST_DISCRETE_INPUT_WITH_POS_LEN);
        let dec_pos = FastDiscreteInputDatagram::decode(raw_pos).unwrap();
        assert_eq!(dec_pos, db_pos);
        assert_eq!(dec_pos.pos, Some((0.25, 0.75)));

        // input_seq == 0 must be rejected on fast discrete companion datagram
        let bad_seq = FastDiscreteInputDatagram::key(0, 0x41, 0x1E, true, false);
        assert!(FastDiscreteInputDatagram::decode(bad_seq.encode()).is_none());
    }

    #[test]
    fn nack_shards_datagram_roundtrip_and_rejection() {
        let missing = [10u16, 11, 14, 57];
        let nack = NackShardsDatagram::from_missing_indices(777, true, &missing).unwrap();
        let raw = nack.encode();
        assert_eq!(raw.len(), NACK_SHARDS_LEN);
        assert_eq!(raw[0], MEDIA_NACK_SHARDS);
        let dec = NackShardsDatagram::decode(raw).unwrap();
        assert_eq!(dec, nack);
        assert!(dec.is_keyframe());
        assert_eq!(dec.missing_indices(), vec![10, 11, 14, 57]);

        // Empty mask and wrong lengths must be rejected
        let zero_mask = NackShardsDatagram {
            frame_id: 1,
            base_shard: 0,
            missing_mask_48: 0,
            flags: 0,
        };
        assert!(NackShardsDatagram::decode(zero_mask.encode()).is_none());
        assert!(NackShardsDatagram::decode(Bytes::from_static(&[MEDIA_NACK_SHARDS; 13])).is_none());

        // Node B3: NACK_FLAG_INVALIDATE_LTR (0x02) allows zero missing_mask_48
        let ltr = NackShardsDatagram::for_ltr_invalidate(4242);
        let ltr_raw = ltr.encode();
        assert_eq!(ltr_raw.len(), NACK_SHARDS_LEN);
        assert_eq!(ltr_raw[0], MEDIA_NACK_SHARDS);
        let ltr_dec = NackShardsDatagram::decode(ltr_raw).unwrap();
        assert_eq!(ltr_dec, ltr);
        assert!(ltr_dec.is_ltr_invalidate());
        assert!(!ltr_dec.is_keyframe());
        assert_eq!(ltr_dec.frame_id, 4242);
        assert!(ltr_dec.missing_indices().is_empty());
    }
}
