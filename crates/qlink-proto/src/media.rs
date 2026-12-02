//! Compact fixed-size binary headers for QUIC Unreliable Datagrams (Video + FEC & Audio).
//!
//! Zero Protobuf overhead on the hot media path so every byte counts under the 1200-byte MTU.

use bytes::{Buf, BufMut, Bytes, BytesMut};

/// Media datagram kind tag (first byte inside a QUIC Datagram).
pub const MEDIA_VIDEO_SHARD: u8 = 0x10;
pub const MEDIA_AUDIO_OPUS: u8 = 0x20;
/// 48kHz stereo IMA-ADPCM (4:1 compression, self-contained 20ms frame = 968B < 1200B MTU).
pub const MEDIA_AUDIO_ADPCM: u8 = 0x21;
/// Viewer -> Host bidirectional remote microphone (48kHz stereo IMA-ADPCM, 20ms = 968B).
pub const MEDIA_MIC_ADPCM: u8 = 0x22;
/// Viewer -> Host 0-RTT unreliable absolute mouse position datagram (13 bytes, zero HOL blocking).
pub const MEDIA_INPUT_MOUSE_ABS: u8 = 0x23;

/// Flags for `VideoShardHeader`.
pub const FLAG_KEYFRAME: u8 = 0x01;
pub const FLAG_NEW_FRAME: u8 = 0x02;

/// Fixed 20-byte header carried by every Video FEC shard datagram:
/// `[0] kind (0x10)`
/// `[1] codec (VideoCodec as u8)`
/// `[2] flags (bit0=keyframe, bit1=new_frame)`
/// `[3] display_index`
/// `[4..8] frame_id (u32 BE)`
/// `[8..12] rtp_ts_90k (u32 BE)`
/// `[12..14] shard_index (u16 BE)` (0..data_shards are data, data_shards..data+parity are FEC parity)
/// `[14..16] data_shards (u16 BE)`
/// `[16..18] parity_shards (u16 BE)`
/// `[18..20] frame_len_lo / reserved` -> wait: full `frame_len` needs u32! Let's make it 22 bytes so 4K IDR frames (>64KB) fit cleanly!
pub const VIDEO_SHARD_HEADER_LEN: usize = 22;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
}

impl VideoShardHeader {
    pub fn encode(&self, payload: &[u8]) -> Bytes {
        let mut buf = BytesMut::with_capacity(VIDEO_SHARD_HEADER_LEN + payload.len());
        buf.put_u8(MEDIA_VIDEO_SHARD);
        buf.put_u8(self.codec);
        buf.put_u8(self.flags);
        buf.put_u8(self.display_index);
        buf.put_u32(self.frame_id);
        buf.put_u32(self.rtp_ts_90k);
        buf.put_u16(self.shard_index);
        buf.put_u16(self.data_shards);
        buf.put_u16(self.parity_shards);
        buf.put_u32(self.frame_byte_len);
        buf.put_slice(payload);
        buf.freeze()
    }

    pub fn decode(mut data: Bytes) -> Option<(Self, Bytes)> {
        if data.len() < VIDEO_SHARD_HEADER_LEN || data[0] != MEDIA_VIDEO_SHARD {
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
            },
            data,
        ))
    }

    pub fn is_keyframe(&self) -> bool {
        self.flags & FLAG_KEYFRAME != 0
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
                && data[0] != MEDIA_MIC_ADPCM)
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
}
