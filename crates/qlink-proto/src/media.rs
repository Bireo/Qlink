//! Compact fixed-size binary headers for QUIC Unreliable Datagrams (Video + FEC & Audio).
//!
//! Zero Protobuf overhead on the hot media path so every byte counts under the 1200-byte MTU.

use bytes::{Buf, BufMut, Bytes, BytesMut};

/// Media datagram kind tag (first byte inside a QUIC Datagram).
pub const MEDIA_VIDEO_SHARD: u8 = 0x10;
/// v2.2 Video FEC shard datagram with 10us segmented telemetry & extended capability flags (32B header).
pub const MEDIA_VIDEO_SHARD_V2: u8 = 0x11;
/// Phase C (Node C2): Cross-frame sliding-window RLNC v1 video datagram (`0x12`).
pub const MEDIA_VIDEO_RLNC_V1: u8 = 0x12;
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
/// Viewer -> Host 0-RTT native multi-touch frame datagram (up to 5 contacts, `InjectTouchInput`).
pub const MEDIA_INPUT_TOUCH: u8 = 0x2A;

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
/// Host encoder explicitly executed `nvEncInvalidateRefFrames` LTR recovery on this `0x11` frame
/// (strictly isolated to `0x11` headers; `0x12` RLNC reuses bit 6 as `FLAG_RLNC_REPAIR = 0x40`).
pub const FLAG_LTR_RECOVERY: u8 = 0x40;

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

    pub fn is_ltr_recovery(&self) -> bool {
        self.flags & FLAG_LTR_RECOVERY != 0
    }

    pub fn is_intra_refresh(&self) -> bool {
        self.flags & FLAG_INTRA_REFRESH != 0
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

/// Compact 0-RTT multi-touch contact phase for `FastTouchDatagram` (`0x2A`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchContactPhase {
    Down = 1,
    Move = 2,
    Up = 3,
    Cancel = 4,
}

impl TouchContactPhase {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Down),
            2 => Some(Self::Move),
            3 => Some(Self::Up),
            4 => Some(Self::Cancel),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchContact {
    pub pointer_id: u32,
    pub phase: TouchContactPhase,
    pub x: f32,
    pub y: f32,
}

/// Variable-length 0-RTT native multi-touch frame datagram (`0x2A`, max 5 contacts = 71 bytes):
/// `[0] kind (0x2A) | [1..5] seq (u32 BE) | [5] count (1..=5)`
/// followed by `count` entries of `[pointer_id: u32 BE | phase: u8 | x: f32 BE | y: f32 BE]` (13B each).
pub const MAX_FAST_TOUCH_CONTACTS: usize = 5;
pub const FAST_TOUCH_CONTACT_LEN: usize = 13;

#[derive(Clone, Debug, PartialEq)]
pub struct FastTouchDatagram {
    pub seq: u32,
    pub contacts: Vec<TouchContact>,
}

impl FastTouchDatagram {
    pub fn encode(&self) -> Bytes {
        let count = self.contacts.len().min(MAX_FAST_TOUCH_CONTACTS);
        let mut buf = BytesMut::with_capacity(6 + count * FAST_TOUCH_CONTACT_LEN);
        buf.put_u8(MEDIA_INPUT_TOUCH);
        buf.put_u32(self.seq);
        buf.put_u8(count as u8);
        for c in self.contacts.iter().take(count) {
            buf.put_u32(c.pointer_id);
            buf.put_u8(c.phase as u8);
            buf.put_f32(if c.x.is_finite() { c.x.clamp(0.0, 1.0) } else { 0.5 });
            buf.put_f32(if c.y.is_finite() { c.y.clamp(0.0, 1.0) } else { 0.5 });
        }
        buf.freeze()
    }

    pub fn decode(mut data: Bytes) -> Option<Self> {
        if data.len() < 6 || data[0] != MEDIA_INPUT_TOUCH {
            return None;
        }
        let _kind = data.get_u8();
        let seq = data.get_u32();
        let count = data.get_u8() as usize;
        if count == 0 || count > MAX_FAST_TOUCH_CONTACTS {
            return None;
        }
        if data.remaining() != count * FAST_TOUCH_CONTACT_LEN {
            return None;
        }
        let mut contacts = Vec::with_capacity(count);
        for _ in 0..count {
            let pointer_id = data.get_u32();
            let phase = TouchContactPhase::from_u8(data.get_u8())?;
            let x = data.get_f32();
            let y = data.get_f32();
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            contacts.push(TouchContact {
                pointer_id,
                phase,
                x: x.clamp(0.0, 1.0),
                y: y.clamp(0.0, 1.0),
            });
        }
        Some(Self { seq, contacts })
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

/// Phase C (Node C2): `0x12` RLNC bit6 = repair packet (`1`) vs source packet (`0`).
pub const FLAG_RLNC_REPAIR: u8 = 0x40;
/// Phase C (Node C2): `0x12` RLNC bit7 = last source shard of the frame (`end_of_frame`).
pub const FLAG_RLNC_END_OF_FRAME: u8 = 0x80;
/// Maximum number of consecutive source symbols covered by a single RLNC repair window (`W <= 16`).
pub const MAX_RLNC_WINDOW: usize = 16;
/// Maximum number of frame boundary descriptors carried in a single RLNC repair header (`B <= 4`).
pub const MAX_RLNC_BOUNDARIES: usize = 4;
/// Maximum sliding-window time span in milliseconds (`28 ms`, matching `REORDER_GRACE`).
pub const MAX_RLNC_WINDOW_SPAN_MS: u64 = 28;
/// Fixed 34-byte header size for `0x12` RLNC source packets.
pub const RLNC_SOURCE_HEADER_LEN: usize = 34;
/// Fixed 26-byte prefix size for `0x12` RLNC repair packets (before `coeffs` and `boundaries`).
pub const RLNC_REPAIR_PREFIX_LEN: usize = 26;
/// Fixed 20-byte size of each `RlncFrameBoundary` entry in a `0x12` RLNC repair header.
pub const RLNC_BOUNDARY_LEN: usize = 20;
/// Worst-case `0x12` RLNC repair header length (`26 + 16 + 4 * 20 = 122` bytes).
pub const MAX_RLNC_REPAIR_HEADER_LEN: usize =
    RLNC_REPAIR_PREFIX_LEN + MAX_RLNC_WINDOW + MAX_RLNC_BOUNDARIES * RLNC_BOUNDARY_LEN;
/// Maximum shards per frame / max RLNC shard payload bound (anti-OOM).
pub const MAX_RLNC_SHARDS: usize = 2048;

/// Phase C (Node C2): Real-time Kill-Switch reading `QLINK_FEC_MODE` (NEVER uses `OnceLock`/`LazyLock`).
///
/// Returns `true` when `QLINK_FEC_MODE` trimmed equals `"rs_block"` (ASCII case-insensitive),
/// disabling `0x12` RLNC and falling back to `0x11` block Reed-Solomon.
#[inline]
pub fn is_rlnc_disabled() -> bool {
    std::env::var("QLINK_FEC_MODE")
        .ok()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("rs_block"))
}

/// Deterministic shard payload slice length for shard `shard_index` under `(frame_byte_len, data_shards)`.
///
/// Uses `shard_len = frame_byte_len.div_ceil(data_shards).max(1)` with shard `i` occupying
/// `[i * shard_len .. min((i + 1) * shard_len, frame_byte_len)]`.
#[inline]
pub fn rlnc_shard_slice_len(
    frame_byte_len: u32,
    data_shards: u16,
    shard_index: u16,
) -> Option<usize> {
    if frame_byte_len == 0 || data_shards == 0 || usize::from(data_shards) > MAX_RLNC_SHARDS {
        return None;
    }
    if shard_index >= data_shards {
        return None;
    }
    let total = frame_byte_len as usize;
    let k = usize::from(data_shards);
    let shard_len = total.div_ceil(k).max(1);
    let start = usize::from(shard_index).checked_mul(shard_len)?;
    if start >= total {
        return None;
    }
    let end = start.saturating_add(shard_len).min(total);
    Some(end - start)
}

/// Fixed 34-byte big-endian header for `0x12` RLNC source packets (`flags & FLAG_RLNC_REPAIR == 0`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RlncSourceHeader {
    pub codec: u8,
    pub flags: u8,
    pub display_index: u8,
    pub frame_id: u32,
    pub rtp_ts_90k: u32,
    pub symbol_seq: u32,
    pub shard_index: u16,
    pub data_shards: u16,
    pub frame_byte_len: u32,
    pub cap_delta_10us: u16,
    pub enc_delta_10us: u16,
    pub send_ts_ms_low: u16,
    pub session_clock_us: u32,
}

impl RlncSourceHeader {
    /// Encodes the 34-byte big-endian source header and `payload` into `buf`.
    pub fn encode_into(&self, buf: &mut BytesMut, payload: &[u8]) {
        buf.reserve(RLNC_SOURCE_HEADER_LEN + payload.len());
        buf.put_u8(MEDIA_VIDEO_RLNC_V1);
        buf.put_u8(self.codec);
        buf.put_u8(self.flags & !FLAG_RLNC_REPAIR);
        buf.put_u8(self.display_index);
        buf.put_u32(self.frame_id);
        buf.put_u32(self.rtp_ts_90k);
        buf.put_u32(self.symbol_seq);
        buf.put_u16(self.shard_index);
        buf.put_u16(self.data_shards);
        buf.put_u32(self.frame_byte_len);
        buf.put_u16(self.cap_delta_10us);
        buf.put_u16(self.enc_delta_10us);
        buf.put_u16(self.send_ts_ms_low);
        buf.put_u32(self.session_clock_us);
        buf.put_slice(payload);
    }

    /// Convenience encoder allocating a new `Bytes` buffer.
    pub fn encode(&self, payload: &[u8]) -> Bytes {
        let mut buf = BytesMut::with_capacity(RLNC_SOURCE_HEADER_LEN + payload.len());
        self.encode_into(&mut buf, payload);
        buf.freeze()
    }

    /// Decodes and validates a `0x12` RLNC source datagram.
    pub fn decode(mut data: Bytes) -> Option<(Self, Bytes)> {
        if data.len() < RLNC_SOURCE_HEADER_LEN || data[0] != MEDIA_VIDEO_RLNC_V1 {
            return None;
        }
        if (data[2] & FLAG_RLNC_REPAIR) != 0 {
            return None;
        }
        let _kind = data.get_u8();
        let codec = data.get_u8();
        let flags = data.get_u8();
        let display_index = data.get_u8();
        let frame_id = data.get_u32();
        let rtp_ts_90k = data.get_u32();
        let symbol_seq = data.get_u32();
        let shard_index = data.get_u16();
        let data_shards = data.get_u16();
        let frame_byte_len = data.get_u32();
        let cap_delta_10us = data.get_u16();
        let enc_delta_10us = data.get_u16();
        let send_ts_ms_low = data.get_u16();
        let session_clock_us = data.get_u32();

        let expected_len = rlnc_shard_slice_len(frame_byte_len, data_shards, shard_index)?;
        if data.is_empty() || data.len() > MAX_RLNC_SHARDS || data.len() != expected_len {
            return None;
        }

        Some((
            Self {
                codec,
                flags,
                display_index,
                frame_id,
                rtp_ts_90k,
                symbol_seq,
                shard_index,
                data_shards,
                frame_byte_len,
                cap_delta_10us,
                enc_delta_10us,
                send_ts_ms_low,
                session_clock_us,
            },
            data,
        ))
    }

    pub fn is_keyframe(&self) -> bool {
        (self.flags & FLAG_KEYFRAME) != 0
    }

    pub fn is_end_of_frame(&self) -> bool {
        (self.flags & FLAG_RLNC_END_OF_FRAME) != 0
    }

    pub fn is_intra_refresh(&self) -> bool {
        (self.flags & FLAG_INTRA_REFRESH) != 0
    }
}

/// Fixed 20-byte big-endian per-frame descriptor inside `RlncRepairHeader`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RlncFrameBoundary {
    pub frame_id: u32,
    pub rtp_ts_90k: u32,
    pub frame_byte_len: u32,
    pub data_shards: u16,
    pub first_shard_idx: u16,
    pub first_sym_offset: u8,
    pub sym_count: u8,
    pub frame_flags: u8,
    pub reserved: u8,
}

impl RlncFrameBoundary {
    pub fn encode_into(&self, buf: &mut BytesMut) {
        buf.put_u32(self.frame_id);
        buf.put_u32(self.rtp_ts_90k);
        buf.put_u32(self.frame_byte_len);
        buf.put_u16(self.data_shards);
        buf.put_u16(self.first_shard_idx);
        buf.put_u8(self.first_sym_offset);
        buf.put_u8(self.sym_count);
        buf.put_u8(self.frame_flags);
        buf.put_u8(self.reserved);
    }

    pub fn decode(mut slice: &[u8]) -> Option<Self> {
        if slice.len() < RLNC_BOUNDARY_LEN {
            return None;
        }
        let frame_id = slice.get_u32();
        let rtp_ts_90k = slice.get_u32();
        let frame_byte_len = slice.get_u32();
        let data_shards = slice.get_u16();
        let first_shard_idx = slice.get_u16();
        let first_sym_offset = slice.get_u8();
        let sym_count = slice.get_u8();
        let frame_flags = slice.get_u8();
        let reserved = slice.get_u8();
        Some(Self {
            frame_id,
            rtp_ts_90k,
            frame_byte_len,
            data_shards,
            first_shard_idx,
            first_sym_offset,
            sym_count,
            frame_flags,
            reserved,
        })
    }
}

/// Variable-size `0x12` RLNC repair header: `26B` prefix + `W` bytes `coeffs` + `B * 20` bytes `boundaries`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RlncRepairHeader {
    pub codec: u8,
    pub flags: u8,
    pub display_index: u8,
    pub head_frame_id: u32,
    pub repair_seq: u32,
    pub window_base_seq: u32,
    pub repair_shard_len: u16,
    pub send_ts_ms_low: u16,
    pub session_clock_us: u32,
    pub coeffs: Vec<u8>,
    pub boundaries: Vec<RlncFrameBoundary>,
}

impl RlncRepairHeader {
    pub fn header_len(&self) -> usize {
        RLNC_REPAIR_PREFIX_LEN + self.coeffs.len() + self.boundaries.len() * RLNC_BOUNDARY_LEN
    }

    fn validate_fields(&self) -> Result<(), &'static str> {
        let w = self.coeffs.len();
        let b = self.boundaries.len();
        if !(1..=MAX_RLNC_WINDOW).contains(&w) {
            return Err("RLNC window_span out of 1..=16");
        }
        if !(1..=MAX_RLNC_BOUNDARIES).contains(&b) {
            return Err("RLNC boundary_count out of 1..=4");
        }
        let rlen = usize::from(self.repair_shard_len);
        if !(1..=MAX_RLNC_SHARDS).contains(&rlen) {
            return Err("RLNC repair_shard_len out of 1..=2048");
        }
        if self.coeffs.iter().all(|&c| c == 0) {
            return Err("RLNC repair coeffs all zero");
        }
        let mut covered_mask: u16 = 0;
        for entry in &self.boundaries {
            if entry.frame_byte_len == 0
                || !(1..=MAX_RLNC_SHARDS).contains(&usize::from(entry.data_shards))
                || entry.sym_count == 0
            {
                return Err("RLNC boundary invalid frame metadata");
            }
            let sym_end = usize::from(entry.first_sym_offset) + usize::from(entry.sym_count);
            let shard_end = usize::from(entry.first_shard_idx) + usize::from(entry.sym_count);
            if sym_end > w || shard_end > usize::from(entry.data_shards) {
                return Err("RLNC boundary exceeds window or data_shards");
            }
            for off in usize::from(entry.first_sym_offset)..sym_end {
                let bit = 1u16 << off;
                if (covered_mask & bit) != 0 {
                    return Err("RLNC boundary symbol overlap");
                }
                covered_mask |= bit;
            }
            let last_idx = (shard_end - 1) as u16;
            let first_len = rlnc_shard_slice_len(
                entry.frame_byte_len,
                entry.data_shards,
                entry.first_shard_idx,
            )
            .ok_or("RLNC boundary first shard out of range")?;
            let last_len = rlnc_shard_slice_len(
                entry.frame_byte_len,
                entry.data_shards,
                last_idx,
            )
            .ok_or("RLNC boundary last shard out of range")?;
            if first_len > rlen || last_len > rlen {
                return Err("RLNC boundary shard exceeds repair_shard_len");
            }
        }
        Ok(())
    }

    /// Encodes the repair header and `coded_payload` into `buf`.
    pub fn encode_into(
        &self,
        buf: &mut BytesMut,
        coded_payload: &[u8],
    ) -> Result<(), &'static str> {
        self.validate_fields()?;
        if coded_payload.len() != usize::from(self.repair_shard_len) {
            return Err("RLNC coded_payload length mismatch");
        }
        buf.reserve(self.header_len() + coded_payload.len());
        buf.put_u8(MEDIA_VIDEO_RLNC_V1);
        buf.put_u8(self.codec);
        buf.put_u8(self.flags | FLAG_RLNC_REPAIR);
        buf.put_u8(self.display_index);
        buf.put_u32(self.head_frame_id);
        buf.put_u32(self.repair_seq);
        buf.put_u32(self.window_base_seq);
        buf.put_u8(self.coeffs.len() as u8);
        buf.put_u8(self.boundaries.len() as u8);
        buf.put_u16(self.repair_shard_len);
        buf.put_u16(self.send_ts_ms_low);
        buf.put_u32(self.session_clock_us);
        buf.put_slice(&self.coeffs);
        for entry in &self.boundaries {
            entry.encode_into(buf);
        }
        buf.put_slice(coded_payload);
        Ok(())
    }

    /// Convenience encoder allocating a new `Bytes` buffer.
    pub fn encode(&self, coded_payload: &[u8]) -> Result<Bytes, &'static str> {
        let mut buf = BytesMut::with_capacity(self.header_len() + coded_payload.len());
        self.encode_into(&mut buf, coded_payload)?;
        Ok(buf.freeze())
    }

    /// Decodes and strictly validates a `0x12` RLNC repair datagram.
    pub fn decode(mut data: Bytes) -> Option<(Self, Bytes)> {
        if data.len() < RLNC_REPAIR_PREFIX_LEN || data[0] != MEDIA_VIDEO_RLNC_V1 {
            return None;
        }
        if (data[2] & FLAG_RLNC_REPAIR) == 0 {
            return None;
        }
        let _kind = data.get_u8();
        let codec = data.get_u8();
        let flags = data.get_u8();
        let display_index = data.get_u8();
        let head_frame_id = data.get_u32();
        let repair_seq = data.get_u32();
        let window_base_seq = data.get_u32();
        let window_span = usize::from(data.get_u8());
        let boundary_count = usize::from(data.get_u8());
        let repair_shard_len = data.get_u16();
        let send_ts_ms_low = data.get_u16();
        let session_clock_us = data.get_u32();

        if !(1..=MAX_RLNC_WINDOW).contains(&window_span)
            || !(1..=MAX_RLNC_BOUNDARIES).contains(&boundary_count)
            || !(1..=MAX_RLNC_SHARDS).contains(&usize::from(repair_shard_len))
        {
            return None;
        }

        let needed = window_span + boundary_count * RLNC_BOUNDARY_LEN + usize::from(repair_shard_len);
        if data.len() != needed {
            return None;
        }

        let coeffs = data.split_to(window_span).to_vec();
        let mut boundaries = Vec::with_capacity(boundary_count);
        for _ in 0..boundary_count {
            let chunk = data.split_to(RLNC_BOUNDARY_LEN);
            boundaries.push(RlncFrameBoundary::decode(&chunk)?);
        }

        let hdr = Self {
            codec,
            flags,
            display_index,
            head_frame_id,
            repair_seq,
            window_base_seq,
            repair_shard_len,
            send_ts_ms_low,
            session_clock_us,
            coeffs,
            boundaries,
        };
        hdr.validate_fields().ok()?;
        Some((hdr, data))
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

    #[test]
    fn rlnc_source_and_repair_header_roundtrip_and_bounds_rejection() {
        let src = RlncSourceHeader {
            codec: 2,
            flags: FLAG_KEYFRAME | FLAG_NEW_FRAME | FLAG_RLNC_END_OF_FRAME | FLAG_RLNC_REPAIR,
            display_index: 1,
            frame_id: 42,
            rtp_ts_90k: 90_000,
            symbol_seq: 1005,
            shard_index: 1,
            data_shards: 3,
            frame_byte_len: 2500,
            cap_delta_10us: 120,
            enc_delta_10us: 340,
            send_ts_ms_low: 0x1234,
            session_clock_us: 987_654,
        };
        let payload = vec![0xABu8; 834];
        let wire = src.encode(&payload);
        assert_eq!(wire[0], MEDIA_VIDEO_RLNC_V1);
        assert_eq!(wire.len(), RLNC_SOURCE_HEADER_LEN + payload.len());
        let (dec_src, dec_pl) = RlncSourceHeader::decode(wire).unwrap();
        assert_eq!(dec_src.flags & FLAG_RLNC_REPAIR, 0);
        assert_eq!(dec_src.symbol_seq, 1005);
        assert_eq!(dec_src.shard_index, 1);
        assert_eq!(dec_src.data_shards, 3);
        assert!(dec_src.is_keyframe());
        assert!(dec_src.is_end_of_frame());
        assert_eq!(&dec_pl[..], payload.as_slice());

        // Reject invalid source shard_index >= data_shards or data_shards > 2048
        let bad_idx = RlncSourceHeader {
            shard_index: 3,
            ..src
        };
        assert!(RlncSourceHeader::decode(bad_idx.encode(&payload)).is_none());
        let bad_k = RlncSourceHeader {
            data_shards: 2049,
            ..src
        };
        assert!(RlncSourceHeader::decode(bad_k.encode(&payload)).is_none());
        // Reject truncated or oversized 0x12 source payload that does not match rlnc_shard_slice_len
        assert!(RlncSourceHeader::decode(src.encode(&payload[..payload.len() - 1])).is_none());
        let mut oversized = payload.clone();
        oversized.push(0xCD);
        assert!(RlncSourceHeader::decode(src.encode(&oversized)).is_none());

        // Repair header roundtrip (W = 4, B = 2)
        let rep = RlncRepairHeader {
            codec: 2,
            flags: FLAG_RLNC_REPAIR,
            display_index: 0,
            head_frame_id: 43,
            repair_seq: 7,
            window_base_seq: 1000,
            repair_shard_len: 900,
            send_ts_ms_low: 0x5678,
            session_clock_us: 1_111_222,
            coeffs: vec![3, 19, 77, 255],
            boundaries: vec![
                RlncFrameBoundary {
                    frame_id: 42,
                    rtp_ts_90k: 90_000,
                    frame_byte_len: 1800,
                    data_shards: 2,
                    first_shard_idx: 0,
                    first_sym_offset: 0,
                    sym_count: 2,
                    frame_flags: FLAG_KEYFRAME,
                    reserved: 0,
                },
                RlncFrameBoundary {
                    frame_id: 43,
                    rtp_ts_90k: 91_500,
                    frame_byte_len: 1600,
                    data_shards: 2,
                    first_shard_idx: 0,
                    first_sym_offset: 2,
                    sym_count: 2,
                    frame_flags: FLAG_NEW_FRAME,
                    reserved: 0,
                },
            ],
        };
        let coded = vec![0x55u8; 900];
        let rep_wire = rep.encode(&coded).unwrap();
        assert_eq!(rep_wire.len(), RLNC_REPAIR_PREFIX_LEN + 4 + 2 * RLNC_BOUNDARY_LEN + 900);
        let (dec_rep, dec_coded) = RlncRepairHeader::decode(rep_wire.clone()).unwrap();
        assert_eq!(dec_rep, rep);
        assert_eq!(&dec_coded[..], coded.as_slice());

        // Worst-case repair header size <= 122B
        assert_eq!(MAX_RLNC_REPAIR_HEADER_LEN, 122);

        // Reject truncated repair packet
        assert!(RlncRepairHeader::decode(rep_wire.slice(..rep_wire.len() - 1)).is_none());

        // Reject W > 16 or B > 4 or out-of-range boundary offset on wire
        let mut bad_w = rep_wire.to_vec();
        bad_w[16] = 17;
        assert!(RlncRepairHeader::decode(Bytes::from(bad_w)).is_none());

        let mut bad_b = rep_wire.to_vec();
        bad_b[17] = 5;
        assert!(RlncRepairHeader::decode(Bytes::from(bad_b)).is_none());

        // Reject boundary exceeding W or data_shards
        let mut bad_off = rep.clone();
        bad_off.boundaries[1].first_sym_offset = 3; // 3 + 2 = 5 > W(4)
        assert!(bad_off.encode(&coded).is_err());
        let mut bad_shard = rep;
        bad_shard.boundaries[1].first_shard_idx = 1; // 1 + 2 = 3 > data_shards(2)
        assert!(bad_shard.encode(&coded).is_err());
    }

    #[test]
    fn rlnc_kill_switch_reads_env_realtime() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ENV_LOCK.lock().unwrap();
        let prev = std::env::var("QLINK_FEC_MODE").ok();
        struct Restore(Option<String>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("QLINK_FEC_MODE", v),
                    None => std::env::remove_var("QLINK_FEC_MODE"),
                }
            }
        }
        let _restore = Restore(prev);

        std::env::remove_var("QLINK_FEC_MODE");
        assert!(!is_rlnc_disabled());
        std::env::set_var("QLINK_FEC_MODE", "  Rs_Block ");
        assert!(is_rlnc_disabled());
        std::env::set_var("QLINK_FEC_MODE", "rlnc");
        assert!(!is_rlnc_disabled());
    }

    #[test]
    fn fast_touch_datagram_roundtrip_and_bounds() {
        let dg = FastTouchDatagram {
            seq: 42,
            contacts: vec![
                TouchContact { pointer_id: 1, phase: TouchContactPhase::Down, x: 0.25, y: 0.75 },
                TouchContact { pointer_id: 2, phase: TouchContactPhase::Move, x: 0.80, y: 0.15 },
                TouchContact { pointer_id: 3, phase: TouchContactPhase::Up, x: 1.5, y: -0.2 },
            ],
        };
        let wire = dg.encode();
        assert_eq!(wire[0], MEDIA_INPUT_TOUCH);
        assert_eq!(wire.len(), 6 + 3 * FAST_TOUCH_CONTACT_LEN);
        let dec = FastTouchDatagram::decode(wire).expect("valid touch datagram");
        assert_eq!(dec.seq, 42);
        assert_eq!(dec.contacts.len(), 3);
        assert_eq!(dec.contacts[0].phase, TouchContactPhase::Down);
        assert_eq!(dec.contacts[2].x, 1.0);
        assert_eq!(dec.contacts[2].y, 0.0);
        assert!(FastTouchDatagram::decode(Bytes::from_static(&[MEDIA_INPUT_TOUCH, 0, 0, 0, 1, 0])).is_none());
    }
}
