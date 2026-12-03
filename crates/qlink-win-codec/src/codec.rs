//! Phase 3A.2: Unified `VideoEncoder` / `VideoDecoder` traits, `VideoCodecKind` (`AV1 -> HEVC -> H.264`),
//! hardware MFT capability probing, and HEVC VPS/SPS/PPS + AV1 OBU keyframe helpers.

#![cfg(windows)]

use crate::mf_h264::{
    ensure_mf_started, is_h264_idr, DecodedFrame, DecodedOutput, EncodedPacket, MfH264Decoder,
    MfH264Encoder, SharedD3d11Device,
};
use anyhow::Result;
use windows::core::GUID;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::{
    MFVideoFormat_H264, MFVideoFormat_NV12, MFT_CATEGORY_VIDEO_DECODER, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_LOCALMFT,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
};

/// Standard Media Foundation HEVC (H.265) subtype GUID (FourCC `"HEVC"`).
pub const MF_VIDEO_FORMAT_HEVC: GUID = GUID::from_u128(0x43564548_0000_0010_8000_00aa00389b71);
/// Standard Media Foundation AV1 subtype GUID (FourCC `"AV01"`).
pub const MF_VIDEO_FORMAT_AV1: GUID = GUID::from_u128(0x31305641_0000_0010_8000_00aa00389b71);

/// Wire codec identifiers matching `qlink_proto::control::VideoCodec` (`1=H264, 2=HEVC, 3=AV1`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VideoCodecKind {
    H264 = 1,
    Hevc = 2,
    Av1 = 3,
}

impl VideoCodecKind {
    pub fn to_wire_u8(self) -> u8 {
        self as u8
    }

    pub fn to_proto_i32(self) -> i32 {
        self as i32
    }

    pub fn from_wire_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::H264),
            2 => Some(Self::Hevc),
            3 => Some(Self::Av1),
            _ => None,
        }
    }

    pub fn from_proto_i32(v: i32) -> Option<Self> {
        u8::try_from(v).ok().and_then(Self::from_wire_u8)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
        }
    }

    pub fn mf_subtype(self) -> GUID {
        match self {
            Self::H264 => MFVideoFormat_H264,
            Self::Hevc => MF_VIDEO_FORMAT_HEVC,
            Self::Av1 => MF_VIDEO_FORMAT_AV1,
        }
    }

    /// Detects whether an encoded access unit is a random-access keyframe for this codec.
    pub fn is_keyframe(self, data: &[u8]) -> bool {
        match self {
            Self::H264 => is_h264_idr(data),
            Self::Hevc => is_hevc_idr(data),
            Self::Av1 => is_av1_keyframe(data),
        }
    }
}

/// Checks whether an Annex-B HEVC (H.265) bitstream contains an IRAP NAL unit (BLA/IDR/CRA: types 16..=21).
pub fn is_hevc_idr(annex_b: &[u8]) -> bool {
    let mut i = 0;
    while i + 4 <= annex_b.len() {
        let sc = if annex_b[i..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if annex_b[i..].starts_with(&[0, 0, 1]) {
            3
        } else {
            i += 1;
            continue;
        };
        if i + sc < annex_b.len() {
            let nal_type = (annex_b[i + sc] >> 1) & 0x3F;
            if (16..=21).contains(&nal_type) {
                return true;
            }
        }
        i += sc + 1;
    }
    false
}

/// Checks whether an AV1 OBU access unit starts with / contains an `OBU_SEQUENCE_HEADER` (`type == 1`),
/// which precedes every random-access keyframe in low-latency AV1 streams.
pub fn is_av1_keyframe(obu: &[u8]) -> bool {
    let mut pos = 0usize;
    while pos < obu.len() {
        let header = obu[pos];
        if (header & 0x80) != 0 {
            break; // forbidden bit set
        }
        let obu_type = (header >> 3) & 0x0F;
        let has_ext = (header & 0x04) != 0;
        let has_size = (header & 0x02) != 0;
        pos += 1 + usize::from(has_ext);
        if obu_type == 1 {
            return true;
        }
        if !has_size {
            break;
        }
        // Parse LEB128 OBU payload size
        let mut size: usize = 0;
        let mut shift = 0u32;
        let mut valid_leb = false;
        while pos < obu.len() && shift < 28 {
            let b = obu[pos];
            pos += 1;
            size |= ((b & 0x7F) as usize) << shift;
            if (b & 0x80) == 0 {
                valid_leb = true;
                break;
            }
            shift += 7;
        }
        if !valid_leb || pos.saturating_add(size) > obu.len() {
            break;
        }
        pos += size;
    }
    false
}

/// Caches HEVC VPS (32) / SPS (33) / PPS (34) NAL units and guarantees every HEVC IRAP/IDR
/// access unit begins with VPS+SPS+PPS so mid-stream joins and packet-loss recoveries never fail!
pub fn ensure_hevc_idr_has_param_sets(
    bytes: Vec<u8>,
    raw_keyframe: bool,
    cached_vps: &mut Option<Vec<u8>>,
    cached_sps: &mut Option<Vec<u8>>,
    cached_pps: &mut Option<Vec<u8>>,
) -> (Vec<u8>, bool) {
    let mut has_vps = false;
    let mut has_sps = false;
    let mut has_pps = false;
    let mut has_irap = false;

    // Locate Annex-B start codes
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if i + 4 <= bytes.len() && bytes[i..i + 4] == [0, 0, 0, 1] {
            starts.push((i, 4));
            i += 4;
        } else if bytes[i..i + 3] == [0, 0, 1] {
            starts.push((i, 3));
            i += 3;
        } else {
            i += 1;
        }
    }

    for (idx, &(pos, sc)) in starts.iter().enumerate() {
        let end = starts.get(idx + 1).map(|&(next, _)| next).unwrap_or(bytes.len());
        if pos + sc >= end {
            continue;
        }
        let nal_type = (bytes[pos + sc] >> 1) & 0x3F;
        match nal_type {
            32 => {
                has_vps = true;
                *cached_vps = Some(bytes[pos..end].to_vec());
            }
            33 => {
                has_sps = true;
                *cached_sps = Some(bytes[pos..end].to_vec());
            }
            34 => {
                has_pps = true;
                *cached_pps = Some(bytes[pos..end].to_vec());
            }
            16..=21 => {
                has_irap = true;
            }
            _ => {}
        }
    }

    let is_kf = raw_keyframe || has_irap;
    if is_kf && !(has_vps && has_sps && has_pps) {
        if let (Some(vps), Some(sps), Some(pps)) = (cached_vps.as_ref(), cached_sps.as_ref(), cached_pps.as_ref()) {
            let mut out = Vec::with_capacity(vps.len() + sps.len() + pps.len() + bytes.len());
            if !has_vps {
                out.extend_from_slice(vps);
            }
            if !has_sps {
                out.extend_from_slice(sps);
            }
            if !has_pps {
                out.extend_from_slice(pps);
            }
            out.extend_from_slice(&bytes);
            return (out, true);
        }
    }
    (bytes, is_kf)
}

/// Unified hardware/software video encoder abstraction (Phase 3A MF H.264/HEVC/AV1 + Phase 3B Native NVENC).
pub trait VideoEncoder: Send {
    fn codec(&self) -> VideoCodecKind;
    fn name(&self) -> &str;
    fn is_hardware(&self) -> bool;
    fn is_zero_copy(&self) -> bool;
    fn disable_zero_copy(&mut self);
    fn set_bitrate_kbps(&self, bitrate_kbps: u32) -> bool;
    fn encode_d3d11_texture(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>>;
    fn encode_nv12_buffer(&mut self, nv12: &[u8], force_idr: bool) -> Result<Vec<EncodedPacket>>;
    fn encode_bgra(
        &mut self,
        bgra: &[u8],
        src_w: u32,
        src_h: u32,
        src_stride: usize,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>>;
}

/// Unified hardware/software video decoder abstraction (Phase 3A MF H.264/HEVC/AV1 DXVA + NV12 SRV ring).
pub trait VideoDecoder: Send {
    fn codec(&self) -> VideoCodecKind;
    fn name(&self) -> &str;
    fn is_hardware(&self) -> bool;
    fn is_nv12_srv_active(&self) -> bool;
    fn set_prefer_nv12_srv(&mut self, enable: bool);
    fn flush(&mut self);
    fn decode_annex_b_zero_copy(
        &mut self,
        bitstream: &[u8],
        rtp_ts_90k: u32,
        recycle: &mut Option<Vec<u8>>,
    ) -> Result<Vec<DecodedOutput>>;
    fn decode_annex_b_with_recycle(
        &mut self,
        bitstream: &[u8],
        rtp_ts_90k: u32,
        recycle: &mut Option<Vec<u8>>,
    ) -> Result<Vec<DecodedFrame>>;
}

/// Probes locally available Windows Media Foundation hardware encoders in priority order (`AV1 -> HEVC -> H.264`).
/// Always includes `VideoCodecKind::H264` as the universal fallback baseline.
pub fn probe_supported_hw_encoders() -> Vec<VideoCodecKind> {
    let mut out = Vec::new();
    if ensure_mf_started().is_ok() {
        let hw_flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
        for codec in [VideoCodecKind::Av1, VideoCodecKind::Hevc] {
            if crate::mf_h264::has_mft_for_codec(
                MFT_CATEGORY_VIDEO_ENCODER,
                hw_flags,
                Some(MFVideoFormat_NV12),
                Some(codec.mf_subtype()),
            ) {
                out.push(codec);
            }
        }
    }
    out.push(VideoCodecKind::H264);
    out
}

/// Probes locally available Windows Media Foundation decoders in priority order (`AV1 -> HEVC -> H.264`).
/// Always includes `VideoCodecKind::H264` as the universal fallback baseline.
pub fn probe_supported_hw_decoders() -> Vec<VideoCodecKind> {
    let mut out = Vec::new();
    if ensure_mf_started().is_ok() {
        let dec_flags = MFT_ENUM_FLAG_HARDWARE
            | MFT_ENUM_FLAG_ASYNCMFT
            | MFT_ENUM_FLAG_SYNCMFT
            | MFT_ENUM_FLAG_LOCALMFT
            | MFT_ENUM_FLAG_SORTANDFILTER;
        for codec in [VideoCodecKind::Av1, VideoCodecKind::Hevc] {
            if crate::mf_h264::has_mft_for_codec(
                MFT_CATEGORY_VIDEO_DECODER,
                dec_flags,
                Some(codec.mf_subtype()),
                Some(MFVideoFormat_NV12),
            ) {
                out.push(codec);
            }
        }
    }
    out.push(VideoCodecKind::H264);
    out
}

/// Automatic `AV1 -> HEVC -> H.264` capability negotiation across Host encoders and Viewer decoders.
pub fn negotiate_best_codec(
    host_encoders: &[VideoCodecKind],
    viewer_decoders: &[VideoCodecKind],
) -> VideoCodecKind {
    for candidate in [VideoCodecKind::Av1, VideoCodecKind::Hevc, VideoCodecKind::H264] {
        if host_encoders.contains(&candidate) && viewer_decoders.contains(&candidate) {
            return candidate;
        }
    }
    VideoCodecKind::H264
}

/// Opens the highest-priority working `VideoEncoder` starting at `preferred` and gracefully falling back
/// down `AV1 -> HEVC -> H.264` if an MFT rejects the target resolution or D3D11 device.
pub fn open_best_video_encoder(
    preferred: VideoCodecKind,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    prefer_hardware: bool,
    shared_d3d11: Option<&ID3D11Device>,
) -> Result<Box<dyn VideoEncoder>> {
    let chain: &[VideoCodecKind] = match preferred {
        VideoCodecKind::Av1 => &[VideoCodecKind::Av1, VideoCodecKind::Hevc, VideoCodecKind::H264],
        VideoCodecKind::Hevc => &[VideoCodecKind::Hevc, VideoCodecKind::H264],
        VideoCodecKind::H264 => &[VideoCodecKind::H264],
    };
    let mut last_err = None;
    for &codec in chain {
        match MfH264Encoder::new_for_codec(
            codec,
            width,
            height,
            fps,
            bitrate_kbps,
            prefer_hardware,
            shared_d3d11,
        ) {
            Ok(enc) => return Ok(Box::new(enc)),
            Err(e) => {
                tracing::warn!(codec = codec.label(), error = %e, "Codec encoder init failed; trying next fallback");
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no working video encoder available")))
}

/// Opens a `VideoDecoder` matching the incoming wire `codec` (`H.264` / `HEVC` / `AV1`).
pub fn open_video_decoder_for_codec(
    codec: VideoCodecKind,
    shared_d3d11: Option<&SharedD3d11Device>,
) -> Result<Box<dyn VideoDecoder>> {
    let dec = MfH264Decoder::new_for_codec(codec, shared_d3d11)?;
    Ok(Box::new(dec))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase3a_negotiates_av1_then_hevc_then_h264_strictly() {
        use VideoCodecKind::*;
        assert_eq!(negotiate_best_codec(&[Av1, Hevc, H264], &[Av1, Hevc, H264]), Av1);
        assert_eq!(negotiate_best_codec(&[Hevc, H264], &[Av1, Hevc, H264]), Hevc);
        assert_eq!(negotiate_best_codec(&[Av1, Hevc, H264], &[Hevc, H264]), Hevc);
        assert_eq!(negotiate_best_codec(&[Av1, Hevc, H264], &[H264]), H264);
        assert_eq!(negotiate_best_codec(&[], &[]), H264);
    }

    #[test]
    fn phase3a_hevc_vps_sps_pps_injection_and_av1_keyframe_detection() {
        // HEVC VPS (type 32 -> 0x40), SPS (type 33 -> 0x42), PPS (type 34 -> 0x44), IDR_W_RADL (type 19 -> 0x26)
        let first_au = vec![
            0, 0, 0, 1, 0x40, 0x01, 0xAA, // VPS
            0, 0, 0, 1, 0x42, 0x01, 0xBB, // SPS
            0, 0, 0, 1, 0x44, 0x01, 0xCC, // PPS
            0, 0, 0, 1, 0x26, 0x01, 0xDD, // IDR
        ];
        assert!(is_hevc_idr(&first_au));
        let (mut vps, mut sps, mut pps) = (None, None, None);
        let (out1, kf1) = ensure_hevc_idr_has_param_sets(first_au, true, &mut vps, &mut sps, &mut pps);
        assert!(kf1);
        assert!(vps.is_some() && sps.is_some() && pps.is_some());
        assert_eq!(out1.len(), 28);

        // Subsequent bare HEVC IDR without VPS/SPS/PPS must receive cached headers prepended!
        let bare_idr = vec![0, 0, 0, 1, 0x26, 0x01, 0xEE];
        let (out2, kf2) = ensure_hevc_idr_has_param_sets(bare_idr, true, &mut vps, &mut sps, &mut pps);
        assert!(kf2);
        assert_eq!(out2.len(), 28);
        assert_eq!(&out2[..7], &[0, 0, 0, 1, 0x40, 0x01, 0xAA]);

        // AV1 OBU_SEQUENCE_HEADER (type=1 -> 0x0A with has_size=1)
        let av1_kf = [0x0Au8, 0x02, 0x11, 0x22, 0x32, 0x01, 0x33];
        let av1_pf = [0x32u8, 0x02, 0x44, 0x55];
        assert!(is_av1_keyframe(&av1_kf));
        assert!(!is_av1_keyframe(&av1_pf));
    }
}
