//! Phase 3A.2: Unified `VideoEncoder` / `VideoDecoder` traits, `VideoCodecKind` (`AV1 -> HEVC -> H.264`),
//! hardware MFT capability probing, and HEVC VPS/SPS/PPS + AV1 OBU keyframe helpers.

#![cfg(windows)]

pub use crate::nvenc::{
    compute_optin_4strip_strips, is_optin_4strip_enabled, validate_single_au_annex_b,
    OptIn4StripController, OptIn4StripPolicy, OptInStripRegion,
};
use crate::mf_h264::{
    ensure_mf_started, is_h264_idr, DecodedFrame, DecodedOutput, EncodedPacket, MfH264Decoder,
    MfH264Encoder, SharedD3d11Device,
};
use anyhow::Result;
use windows::core::GUID;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::{
    MFVideoFormat_AYUV, MFVideoFormat_H264, MFVideoFormat_NV12, MFT_CATEGORY_VIDEO_DECODER,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER,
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
/// access unit strictly starts with `VPS+SPS+PPS` in Annex-B so mid-stream joins, `force_reconfig`,
/// and packet-loss recoveries never stall strict decoders!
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
    let mut first_three_nals: [Option<u8>; 3] = [None, None, None];
    let mut nal_seq_idx = 0usize;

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
        if nal_seq_idx < 3 {
            first_three_nals[nal_seq_idx] = Some(nal_type);
            nal_seq_idx += 1;
        }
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
    let already_starts_with_vsp =
        has_vps && has_sps && has_pps && first_three_nals == [Some(32), Some(33), Some(34)];
    if is_kf && !already_starts_with_vsp {
        if let (Some(vps), Some(sps), Some(pps)) = (cached_vps.as_ref(), cached_sps.as_ref(), cached_pps.as_ref()) {
            let mut out = Vec::with_capacity(vps.len() + sps.len() + pps.len() + bytes.len());
            out.extend_from_slice(vps);
            out.extend_from_slice(sps);
            out.extend_from_slice(pps);
            if !has_vps && !has_sps && !has_pps {
                out.extend_from_slice(&bytes);
            } else {
                for (idx, &(pos, sc)) in starts.iter().enumerate() {
                    let end = starts.get(idx + 1).map(|&(next, _)| next).unwrap_or(bytes.len());
                    if pos + sc < end {
                        let nal_type = (bytes[pos + sc] >> 1) & 0x3F;
                        if matches!(nal_type, 32..=34) {
                            continue;
                        }
                    }
                    out.extend_from_slice(&bytes[pos..end]);
                }
            }
            return (out, true);
        }
    }
    (bytes, is_kf)
}

/// Node B2 异步编码提交结果（供 `VramEncodeWorker` + `NvencBitstreamReaper` 流水线与直调测试共用）。
pub enum AsyncSubmitOutcome {
    /// 已非阻塞提交至 NVENC 硬件，调用方可在锁外等待 `event_handle`（Win32 `HANDLE`），
    /// 触发后再调用 `finish_async_slot(slot_idx)` 取出码流并解除输入映射。
    Pending {
        slot_idx: usize,
        event_handle: usize,
        frame_idx: u32,
        /// 若提交前 3 槽已满，先同步回收的最老槽码流（正常 Reaper 流水线因提前预占槽位恒为 `None`）。
        reaped: Option<(u64, Vec<EncodedPacket>)>,
    },
    /// 当前运行在帧级同步路径（如 MF 编码器、4:4:4 或 `QLINK_DISABLE_NVENC_ASYNC=1`），已直接产出码流。
    Immediate(Vec<EncodedPacket>),
    /// 硬件编码器暂需更多输入帧（`NV_ENC_ERR_NEED_MORE_INPUT`）。
    NeedMoreInput,
}

/// Unified hardware/software video encoder abstraction (Phase 3A MF H.264/HEVC/AV1 + Phase 3B Native NVENC).
pub trait VideoEncoder: Send {
    fn codec(&self) -> VideoCodecKind;
    fn name(&self) -> &str;
    fn is_hardware(&self) -> bool;
    fn is_zero_copy(&self) -> bool;
    fn disable_zero_copy(&mut self);
    /// Returns the encoder's own D3D11 device when hardware-backed (enables zero-copy DXGI
    /// cross-adapter shared-texture handoff on hybrid iGPU + dGPU laptops).
    fn encoder_d3d11_device(&self) -> Option<ID3D11Device> {
        None
    }
    /// Returns `true` when `set_bitrate_kbps` executes in `<1ms` hardware reconfigure without
    /// rebuilding the encoder (e.g. Phase 3B Native NVENC `nvEncReconfigureEncoder`).
    fn supports_instant_bitrate_reconfigure(&self) -> bool {
        false
    }
    /// Returns `true` when encoding true 4:4:4 chroma (no 4:2:0 subsampling loss).
    fn is_chroma_444(&self) -> bool {
        false
    }
    /// Returns `true` when hardware Intra-Refresh is active.
    fn is_intra_refresh_active(&self) -> bool {
        false
    }
    fn set_bitrate_kbps(&self, bitrate_kbps: u32) -> bool;
    /// M2: Single-instance `< 2ms` live resolution + bitrate + QP hot-reconfigure without session teardown
    /// (implemented by Native NVENC via `nvEncReconfigureEncoder`; MF returns `false` -> smooth rebuild).
    fn reconfigure_resolution(
        &mut self,
        _width: u32,
        _height: u32,
        _bitrate_kbps: u32,
        _min_qp: u32,
        _max_qp: u32,
    ) -> bool {
        false
    }
    /// Hot-updates live bitrate, QP bounds, target FPS, and VBV tightness without resetting DPB/IDR (`<1ms` on NVENC).
    fn set_rate_and_qp(
        &self,
        bitrate_kbps: u32,
        min_qp: u32,
        max_qp: u32,
        fps: u32,
        tight_vbv: bool,
    ) -> bool {
        let _ = (min_qp, max_qp, fps, tight_vbv);
        self.set_bitrate_kbps(bitrate_kbps)
    }
    fn encode_d3d11_texture(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>>;
    /// Optional per-frame dirty rectangle hint (in capture source coordinates `src_w x src_h`)
    /// for opt-in NVENC ROI quantization (`QLINK_NVENC_ROI=1`). Default is a no-op so
    /// AMF / oneVPL / MF remain completely untouched.
    fn set_next_frame_dirty_rects(
        &mut self,
        _rects: &[crate::vram_ring::DirtyRect],
        _src_w: u32,
        _src_h: u32,
    ) {
    }
    /// Node B2：实时查询当前是否激活整帧事件异步编码（受 `QLINK_DISABLE_NVENC_ASYNC` 实时控制）。
    fn supports_async_encode(&self) -> bool {
        false
    }
    /// Node B2：返回异步编码环形槽位上限（默认 1，NVENC 异步模式为 3）。
    fn async_slot_count(&self) -> usize {
        1
    }
    /// Node B2（接口 B）：非阻塞提交 D3D11 NV12 纹理到异步编码槽；不支持异步或同步回落时直接执行同步编码。
    fn submit_d3d11_async(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
        _user_tag: u64,
    ) -> Result<AsyncSubmitOutcome> {
        self.encode_d3d11_texture(nv12_tex, force_idr)
            .map(AsyncSubmitOutcome::Immediate)
    }
    /// Node B2：在异步完成事件触发后锁定拷贝码流、解锁并解除输入纹理映射。
    fn finish_async_slot(&mut self, _slot_idx: usize) -> Result<Vec<EncodedPacket>> {
        Ok(Vec::new())
    }
    /// Node B2：当等待超时或异常中断时清理指定异步槽位状态与映射句柄，防止泄漏。
    fn abort_async_slot(&mut self, _slot_idx: usize) {}
    /// Node B2：尝试等待并回收最老一个在飞异步槽位（锁外 `WaitForSingleObject`）。
    fn try_reap_async(&mut self, _timeout_ms: u32) -> Result<Option<(u64, Vec<EncodedPacket>)>> {
        Ok(None)
    }
    /// Node B2：按提交序排空并回收所有在飞异步编码槽位输出。
    fn drain_async_outputs(&mut self) -> Result<Vec<(u64, Vec<EncodedPacket>)>> {
        Ok(Vec::new())
    }
    /// Node B2：标记当前编码器是否挂载了外部 `NvencBitstreamReaper` 线程。
    /// 挂载后 `submit_d3d11_async` 严禁在存在在飞槽时内部抢占 `slot.event`。
    fn set_external_async_reaper(&mut self, _enabled: bool) {}
    /// Node B2：实时检查 `QLINK_NVENC_SLICES` 变化是否需要重配切片模式。
    fn needs_slice_reconfigure(&self) -> bool {
        false
    }
    /// Node B2：实时查询会话初始化时是否激活了硬件异步编码（不读取环境 Kill-Switch）。
    fn is_async_initialized_hw(&self) -> bool {
        false
    }
    /// Node B2：取回在 `set_rate_and_qp` / `reconfigure_resolution` / `invalidate_ref_frame`
    /// 内部排空阶段已硬件取流完成的缓存包（0 静默丢帧）。
    fn take_drained_async_outputs(&mut self) -> Vec<(u64, Vec<EncodedPacket>)> {
        Vec::new()
    }
    /// Node B3：实时查询编码器是否激活 LTR 参考帧失效自愈能力。
    fn supports_ltr(&self) -> bool {
        false
    }
    /// Node B3：使指定编码时间戳（`inputTimeStamp`）及其后受污染的短期参考帧失效，
    /// 令下一帧基于安全 LTR 锚点编出紧凑 P 帧（零 IDR 自愈）。
    fn invalidate_ref_frame(&mut self, _timestamp: u64) -> bool {
        false
    }
    /// Direct BGRA8 VRAM encode (used by Phase 3B Native NVENC True HEVC 4:4:4 via `ARGB` input).
    fn encode_bgra_d3d11_texture(
        &mut self,
        _bgra_tex: &ID3D11Texture2D,
        _force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        Err(anyhow::anyhow!(
            "direct BGRA8 VRAM 4:4:4 encode not supported by this encoder"
        ))
    }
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

    /// Viewer path. Feed every reference frame, returning only the newest
    /// decoded picture and its presentation timestamp in microseconds.
    fn decode_latest(
        &mut self,
        bitstream: &[u8],
        pts_us: u64,
        color: crate::gpu_convert::ColorSpaceMode,
        zero_copy: bool,
        recycle: &mut Option<Vec<u8>>,
    ) -> Result<Option<(DecodedOutput, u64)>> {
        let _ = color;
        let ts = (pts_us.saturating_mul(9) / 100) as u32;
        let pic = if zero_copy {
            self.decode_annex_b_zero_copy(bitstream, ts, recycle)?.pop()
        } else {
            self.decode_annex_b_with_recycle(bitstream, ts, recycle)?.pop().map(DecodedOutput::Cpu)
        };
        Ok(pic.map(|frame| (frame, pts_us)))
    }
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

/// Probes locally available Windows Media Foundation **hardware** decoders (`AV1 -> HEVC -> H.264`).
/// Strictly excludes software `SYNCMFT`/`LOCALMFT` (e.g. Microsoft CPU AV1 Extension) so Viewer
/// never tricks Host into bypassing Native NVENC or pulling PC-to-PC sessions into CPU decode.
/// Always includes `VideoCodecKind::H264` as the universal fallback baseline.
pub fn probe_supported_hw_decoders() -> Vec<VideoCodecKind> {
    let mut out = Vec::new();
    if ensure_mf_started().is_ok() {
        let dec_flags = MFT_ENUM_FLAG_HARDWARE
            | MFT_ENUM_FLAG_ASYNCMFT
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

/// Node D1：实时读取 `QLINK_DISABLE_NATIVE_VENDOR_CODEC` Kill-Switch（严禁使用 `OnceLock` / `LazyLock`）。
/// 当设为 `"1"` / `"true"` / `"on"`（忽略大小写）时，实时跳过 AMD AMF 与 Intel oneVPL 原生编码器，
/// 直接退回 `MfDualSlotEncoder`；不影响 NVIDIA NVENC 路径。
#[inline]
pub fn is_native_vendor_codec_disabled() -> bool {
    std::env::var_os("QLINK_DISABLE_NATIVE_VENDOR_CODEC")
        .and_then(|v| v.into_string().ok())
        .is_some_and(|v| {
            let s = v.trim();
            s == "1" || s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("on")
        })
}

/// Make-before-break dual-slot Media Foundation encoder wrapper (M2 §5.2):
/// initializes the replacement MF encoder slot *before* tearing down the active slot so
/// resolution/codec cutovers never leave a multi-frame blackout gap (≤1 frame transition).
pub struct MfDualSlotEncoder {
    active: Box<dyn VideoEncoder>,
}

impl MfDualSlotEncoder {
    pub fn new(initial: Box<dyn VideoEncoder>) -> Self {
        Self { active: initial }
    }

    pub fn active(&self) -> &dyn VideoEncoder {
        self.active.as_ref()
    }

    pub fn active_mut(&mut self) -> &mut dyn VideoEncoder {
        self.active.as_mut()
    }

    /// Pre-initializes a replacement encoder via `builder` and atomically swaps it in only on success;
    /// if initialization fails, the live encoder keeps running without interruption.
    pub fn swap_make_before_break<F>(&mut self, builder: F) -> Result<()>
    where
        F: FnOnce() -> Result<Box<dyn VideoEncoder>>,
    {
        let next = builder()?;
        let _old = std::mem::replace(&mut self.active, next);
        Ok(())
    }
}

impl VideoEncoder for MfDualSlotEncoder {
    fn codec(&self) -> VideoCodecKind {
        self.active.codec()
    }

    fn name(&self) -> &str {
        self.active.name()
    }

    fn is_hardware(&self) -> bool {
        self.active.is_hardware()
    }

    fn is_zero_copy(&self) -> bool {
        self.active.is_zero_copy()
    }

    fn disable_zero_copy(&mut self) {
        self.active.disable_zero_copy();
    }

    fn encoder_d3d11_device(&self) -> Option<ID3D11Device> {
        self.active.encoder_d3d11_device()
    }

    fn supports_instant_bitrate_reconfigure(&self) -> bool {
        self.active.supports_instant_bitrate_reconfigure()
    }

    fn is_chroma_444(&self) -> bool {
        self.active.is_chroma_444()
    }

    fn is_intra_refresh_active(&self) -> bool {
        self.active.is_intra_refresh_active()
    }

    fn set_bitrate_kbps(&self, bitrate_kbps: u32) -> bool {
        self.active.set_bitrate_kbps(bitrate_kbps)
    }

    fn reconfigure_resolution(
        &mut self,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        min_qp: u32,
        max_qp: u32,
    ) -> bool {
        self.active
            .reconfigure_resolution(width, height, bitrate_kbps, min_qp, max_qp)
    }

    fn set_rate_and_qp(
        &self,
        bitrate_kbps: u32,
        min_qp: u32,
        max_qp: u32,
        fps: u32,
        tight_vbv: bool,
    ) -> bool {
        self.active
            .set_rate_and_qp(bitrate_kbps, min_qp, max_qp, fps, tight_vbv)
    }

    fn encode_d3d11_texture(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        self.active.encode_d3d11_texture(nv12_tex, force_idr)
    }

    fn supports_async_encode(&self) -> bool {
        self.active.supports_async_encode()
    }

    fn async_slot_count(&self) -> usize {
        self.active.async_slot_count()
    }

    fn submit_d3d11_async(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
        user_tag: u64,
    ) -> Result<AsyncSubmitOutcome> {
        self.active.submit_d3d11_async(nv12_tex, force_idr, user_tag)
    }

    fn finish_async_slot(&mut self, slot_idx: usize) -> Result<Vec<EncodedPacket>> {
        self.active.finish_async_slot(slot_idx)
    }

    fn abort_async_slot(&mut self, slot_idx: usize) {
        self.active.abort_async_slot(slot_idx);
    }

    fn try_reap_async(&mut self, timeout_ms: u32) -> Result<Option<(u64, Vec<EncodedPacket>)>> {
        self.active.try_reap_async(timeout_ms)
    }

    fn drain_async_outputs(&mut self) -> Result<Vec<(u64, Vec<EncodedPacket>)>> {
        self.active.drain_async_outputs()
    }

    fn set_external_async_reaper(&mut self, enabled: bool) {
        self.active.set_external_async_reaper(enabled);
    }

    fn needs_slice_reconfigure(&self) -> bool {
        self.active.needs_slice_reconfigure()
    }

    fn is_async_initialized_hw(&self) -> bool {
        self.active.is_async_initialized_hw()
    }

    fn take_drained_async_outputs(&mut self) -> Vec<(u64, Vec<EncodedPacket>)> {
        self.active.take_drained_async_outputs()
    }

    fn supports_ltr(&self) -> bool {
        self.active.supports_ltr()
    }

    fn invalidate_ref_frame(&mut self, timestamp: u64) -> bool {
        self.active.invalidate_ref_frame(timestamp)
    }

    fn encode_bgra_d3d11_texture(
        &mut self,
        bgra_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        self.active.encode_bgra_d3d11_texture(bgra_tex, force_idr)
    }

    fn encode_nv12_buffer(&mut self, nv12: &[u8], force_idr: bool) -> Result<Vec<EncodedPacket>> {
        self.active.encode_nv12_buffer(nv12, force_idr)
    }

    fn encode_bgra(
        &mut self,
        bgra: &[u8],
        src_w: u32,
        src_h: u32,
        src_stride: usize,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        self.active
            .encode_bgra(bgra, src_w, src_h, src_stride, force_idr)
    }
}

/// DXVA2 / D3D11 HEVC Main 444 (8-bit 4:4:4) hardware VLD profile GUID:
/// `{107af0e0-ef1a-4d19-aba8-67a163073d13}`.
pub const D3D11_DECODER_PROFILE_HEVC_VLD_MAIN444: GUID =
    GUID::from_u128(0x107af0e0_ef1a_4d19_aba8_67a163073d13);

/// Phase 3B (R13) Viewer-side strict hardware HEVC 4:4:4 decode capability probe.
/// Returns `true` ONLY when:
/// 1. Local GPU's `ID3D11VideoDevice` advertises `D3D11_DECODER_PROFILE_HEVC_VLD_MAIN444`, AND
/// 2. An installed HEVC MF decoder MFT offers `MFVideoFormat_AYUV` (4:4:4) output!
/// Prevents Viewer from EVER negotiating 4:4:4 into choppy CPU software decode!
pub fn probe_hevc_444_hw_decode(shared_d3d11: Option<&SharedD3d11Device>) -> bool {
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D11::*;

    let has_ayuv_mft = ensure_mf_started().is_ok() && {
        let dec_flags = MFT_ENUM_FLAG_HARDWARE
            | MFT_ENUM_FLAG_ASYNCMFT
            | MFT_ENUM_FLAG_SORTANDFILTER;
        crate::mf_h264::has_mft_for_codec(
            MFT_CATEGORY_VIDEO_DECODER,
            dec_flags,
            Some(MF_VIDEO_FORMAT_HEVC),
            Some(MFVideoFormat_AYUV),
        )
    };
    if !has_ayuv_mft {
        return false;
    }

    let dev: Option<ID3D11Device> = if let Some(s) = shared_d3d11 {
        Some(s.device().clone())
    } else {
        crate::mf_h264::create_shared_video_d3d11_device()
            .ok()
            .map(|s| s.device().clone())
    };
    let Some(dev) = dev else {
        return false;
    };
    unsafe {
        let Ok(vdev) = dev.cast::<ID3D11VideoDevice>() else {
            return false;
        };
        let count = vdev.GetVideoDecoderProfileCount();
        for idx in 0..count {
            if let Ok(guid) = vdev.GetVideoDecoderProfile(idx) {
                if guid == D3D11_DECODER_PROFILE_HEVC_VLD_MAIN444 {
                    return true;
                }
            }
        }
    }
    false
}

/// Phase 3B (R13) strict dual-end HEVC 4:4:4 gate:
/// True 4:4:4 is activated ONLY when codec == HEVC AND BOTH Host NVENC and Viewer DXVA
/// confirmed hardware 4:4:4 support!
#[inline]
pub fn negotiate_hevc_444(
    codec: VideoCodecKind,
    host_nvenc_444: bool,
    viewer_hevc_444_decode: bool,
) -> bool {
    codec == VideoCodecKind::Hevc && host_nvenc_444 && viewer_hevc_444_decode
}

/// Intra-refresh replaces periodic full IDRs with a rolling slice refresh. It removes the
/// multi-hundred-kilobyte keyframe burst that a low-bitrate link cannot deliver inside the
/// receiver's 320 ms assembly budget — but it makes fine detail pulse over the refresh
/// period, so it is only worth it when a full IDR is genuinely unaffordable.
///
/// Threshold: below 0.05 bits per pixel per frame, a full IDR costs more than ~1 s of wire
/// time on the same link and cannot be rescued by FEC or NACK. LAN never needs it.
pub fn should_enable_intra_refresh(
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    is_lan: bool,
) -> bool {
    if is_lan {
        return false;
    }
    let pixels = u64::from(width.max(1)) * u64::from(height.max(1));
    let bits_per_pixel =
        (u64::from(bitrate_kbps) * 1000) as f64 / (pixels as f64 * f64::from(fps.max(1)));
    bits_per_pixel < 0.05
}

/// Phase 3B unified encoder factory:
/// 1. When `prefer_hardware` and `shared_d3d11` is on an NVIDIA adapter (Optimus iGPU safely skipped!),
///    attempts isolated Native NVENC (`nvEncodeAPI64.dll` ULL P1 + `<1ms` reconfigure + Intra-Refresh
///    + optional negotiated True HEVC 4:4:4 + Spatial AQ) FIRST.
/// 2. On ANY error (non-NVIDIA GPU, Optimus iGPU, missing DLL, session limit, AV1), falls back in
///    **0ms** to Phase 3A Windows Media Foundation (`AV1 -> HEVC -> H.264`)!
#[allow(clippy::too_many_arguments)]
pub fn open_best_video_encoder_phase3b(
    preferred: VideoCodecKind,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    prefer_hardware: bool,
    shared_d3d11: Option<&ID3D11Device>,
    allow_sw_fallback: bool,
    enable_hevc_444: bool,
    enable_intra_refresh: bool,
    full_range_bt709: bool,
) -> Result<(Box<dyn VideoEncoder>, u32)> {
    // 1. Isolated Native NVENC attempt:
    //    - Same-GPU zero-copy when capture D3D11 device is already NVIDIA.
    //    - Dedicated RTX dGPU NVENC (cross-adapter NV12 upload) on hybrid-GPU laptops (AMD/Intel
    //      iGPU panel + NVIDIA RTX dGPU) so 2K/3K/4K @ 24-60 Mbps gets low-QP Spatial AQ + <1ms
    //      live bitrate reconfig with ZERO load on the panel-owning iGPU!
    if prefer_hardware && matches!(preferred, VideoCodecKind::Hevc | VideoCodecKind::H264) {
        let same_gpu_nvidia = shared_d3d11.filter(|d| crate::nvenc::is_nvidia_d3d11_device(d));
        let chroma = if enable_hevc_444 && preferred == VideoCodecKind::Hevc {
            crate::nvenc::NvencChromaMode::Yuv444
        } else {
            crate::nvenc::NvencChromaMode::Yuv420
        };
        let opts = crate::nvenc::NvencEncoderOptions {
            codec: preferred,
            width,
            height,
            max_width: width.max(3840),
            max_height: height.max(2160),
            fps,
            bitrate_kbps,
            chroma,
            full_range_bt709,
            enable_intra_refresh,
            enable_spatial_aq: true,
        };
        if let Some(dev) = same_gpu_nvidia {
            match crate::nvenc::NvencEncoder::new_on_d3d11(dev, opts) {
                Ok(enc) => {
                    let applied = enc.fps();
                    return Ok((Box::new(enc), applied));
                }
                Err(e) => {
                    if chroma == crate::nvenc::NvencChromaMode::Yuv444 {
                        tracing::warn!(
                            error = %e,
                            "Native NVENC HEVC 4:4:4 unavailable; retrying NVENC ULL 4:2:0"
                        );
                        let mut opts420 = opts;
                        opts420.chroma = crate::nvenc::NvencChromaMode::Yuv420;
                        if let Ok(enc) = crate::nvenc::NvencEncoder::new_on_d3d11(dev, opts420) {
                            let applied = enc.fps();
                            return Ok((Box::new(enc), applied));
                        }
                    } else {
                        tracing::info!(
                            codec = preferred.label(),
                            error = %e,
                            "Native NVENC unavailable on this device; 0ms fallback to Phase 3A MF"
                        );
                    }
                }
            }
        } else {
            let dgpu_res = match crate::nvenc::NvencEncoder::new_on_dedicated_nvidia(opts) {
                Ok(enc) => Ok(enc),
                Err(e) if chroma == crate::nvenc::NvencChromaMode::Yuv444 => {
                    tracing::warn!(
                        error = %e,
                        "Dedicated NVIDIA dGPU NVENC HEVC 4:4:4 unavailable; retrying dGPU NVENC ULL 4:2:0"
                    );
                    let mut opts420 = opts;
                    opts420.chroma = crate::nvenc::NvencChromaMode::Yuv420;
                    crate::nvenc::NvencEncoder::new_on_dedicated_nvidia(opts420)
                }
                Err(e) => Err(e),
            };
            match dgpu_res {
                Ok(enc) => {
                    let applied = enc.fps();
                    tracing::info!(
                        encoder = %enc.name(),
                        codec = preferred.label(),
                        width,
                        height,
                        bitrate_kbps,
                        chroma_444 = enc.is_chroma_444(),
                        "Hybrid-GPU laptop: activated dedicated NVIDIA RTX NVENC (dGPU) for high-clarity low-QP encoding"
                    );
                    return Ok((Box::new(enc), applied));
                }
                Err(e) => {
                    tracing::warn!(
                        codec = preferred.label(),
                        width,
                        height,
                        bitrate_kbps,
                        error = %e,
                        "Dedicated NVIDIA RTX NVENC init failed on hybrid-GPU host; falling back to Media Foundation"
                    );
                }
            }
        }
    }

    // 2. Node D1 原生 AMD AMF / Intel oneVPL 后端优先选择（受 `QLINK_DISABLE_NATIVE_VENDOR_CODEC` 实时控制）
    if let Some((enc, applied)) = try_open_native_vendor_encoder(
        preferred,
        width,
        height,
        fps,
        bitrate_kbps,
        prefer_hardware,
        shared_d3d11,
        allow_sw_fallback,
        full_range_bt709,
    ) {
        return Ok((enc, applied));
    }

    // 3. 通用 0ms 兜底至 Phase 3A Media Foundation (`MfDualSlotEncoder`：`AV1 -> HEVC -> H.264`，FPS 阶梯)
    let (mf_dual, applied) = open_mf_dual_slot_fallback(
        preferred,
        width,
        height,
        fps,
        bitrate_kbps,
        prefer_hardware,
        shared_d3d11,
        allow_sw_fallback,
    )?;
    Ok((Box::new(mf_dual), applied))
}

/// 在不启用跨卡 NVIDIA dGPU NVENC 的前提下，按 AMD AMF / Intel oneVPL → `MfDualSlotEncoder` 选择编码器
/// （供同卡 AMD/Intel 测试与非 NVIDIA 主机直连复用）。
#[allow(clippy::too_many_arguments)]
pub fn open_vendor_or_mf_encoder_for_d3d11(
    preferred: VideoCodecKind,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    prefer_hardware: bool,
    shared_d3d11: Option<&ID3D11Device>,
    allow_sw_fallback: bool,
    full_range_bt709: bool,
) -> Result<(Box<dyn VideoEncoder>, u32)> {
    if let Some((enc, applied)) = try_open_native_vendor_encoder(
        preferred,
        width,
        height,
        fps,
        bitrate_kbps,
        prefer_hardware,
        shared_d3d11,
        allow_sw_fallback,
        full_range_bt709,
    ) {
        return Ok((enc, applied));
    }
    let (mf_dual, applied) = open_mf_dual_slot_fallback(
        preferred,
        width,
        height,
        fps,
        bitrate_kbps,
        prefer_hardware,
        shared_d3d11,
        allow_sw_fallback,
    )?;
    Ok((Box::new(mf_dual), applied))
}

#[allow(clippy::too_many_arguments)]
fn try_open_native_vendor_encoder(
    preferred: VideoCodecKind,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    prefer_hardware: bool,
    shared_d3d11: Option<&ID3D11Device>,
    allow_sw_fallback: bool,
    full_range_bt709: bool,
) -> Option<(Box<dyn VideoEncoder>, u32)> {
    if !prefer_hardware || is_native_vendor_codec_disabled() {
        return None;
    }

    let shared_vendor = shared_d3d11
        .and_then(crate::amf::query_d3d11_vendor_luid)
        .map(|(vid, _)| vid);

    // AMD AMF (`0x1002`)
    if matches!(preferred, VideoCodecKind::H264 | VideoCodecKind::Hevc)
        && (shared_vendor == Some(crate::amf::AMD_VENDOR_ID) || shared_d3d11.is_none())
    {
        let owned_dev = if shared_d3d11.is_none() {
            crate::amf::create_amd_d3d11_device()
        } else {
            None
        };
        if let Some(dev) = shared_d3d11.or(owned_dev.as_ref()) {
            let opts = crate::amf::AmfEncoderOptions {
                codec: preferred,
                width,
                height,
                fps,
                bitrate_kbps,
                full_range_bt709,
                allow_sw_fallback,
            };
            match crate::amf::AmfEncoder::new_on_d3d11(dev, opts) {
                Ok(enc) => {
                    let applied = enc.fps();
                    return Some((Box::new(enc), applied));
                }
                Err(e) => {
                    tracing::info!(
                        codec = preferred.label(),
                        error = %e,
                        "Native AMD AMF unavailable; falling back to MfDualSlotEncoder"
                    );
                }
            }
        }
    }

    // Intel oneVPL (`0x8086`)
    if matches!(
        preferred,
        VideoCodecKind::H264 | VideoCodecKind::Hevc | VideoCodecKind::Av1
    ) && (shared_vendor == Some(crate::onevpl::INTEL_VENDOR_ID) || shared_d3d11.is_none())
    {
        let owned_dev = if shared_d3d11.is_none() {
            crate::onevpl::create_intel_d3d11_device()
        } else {
            None
        };
        if let Some(dev) = shared_d3d11.or(owned_dev.as_ref()) {
            let opts = crate::onevpl::OneVplEncoderOptions {
                codec: preferred,
                width,
                height,
                fps,
                bitrate_kbps,
                full_range_bt709,
                allow_sw_fallback,
            };
            match crate::onevpl::OneVplEncoder::new_on_d3d11(dev, opts) {
                Ok(enc) => {
                    let applied = enc.fps();
                    return Some((Box::new(enc), applied));
                }
                Err(e) => {
                    tracing::info!(
                        codec = preferred.label(),
                        error = %e,
                        "Native Intel oneVPL unavailable; falling back to MfDualSlotEncoder"
                    );
                }
            }
        }
    }

    None
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn open_mf_dual_slot_fallback(
    preferred: VideoCodecKind,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    prefer_hardware: bool,
    shared_d3d11: Option<&ID3D11Device>,
    allow_sw_fallback: bool,
) -> Result<(MfDualSlotEncoder, u32)> {
    let mut fps_ladder = Vec::with_capacity(3);
    fps_ladder.push(fps);
    if fps > 120 {
        fps_ladder.push(120);
    }
    if fps > 60 {
        fps_ladder.push(60);
    }
    let chain: &[VideoCodecKind] = match preferred {
        VideoCodecKind::Av1 => &[VideoCodecKind::Av1, VideoCodecKind::Hevc, VideoCodecKind::H264],
        VideoCodecKind::Hevc => &[VideoCodecKind::Hevc, VideoCodecKind::H264],
        VideoCodecKind::H264 => &[VideoCodecKind::H264],
    };
    let mut last_err = anyhow::anyhow!("no suitable video encoder found");
    for &codec in chain {
        for &candidate_fps in &fps_ladder {
            let sw_ok = allow_sw_fallback && codec == VideoCodecKind::H264;
            match MfH264Encoder::new_for_codec_opts(
                codec,
                width,
                height,
                candidate_fps,
                bitrate_kbps,
                prefer_hardware,
                shared_d3d11,
                sw_ok,
            ) {
                Ok(enc) => {
                    let applied = enc.fps;
                    return Ok((MfDualSlotEncoder::new(Box::new(enc)), applied));
                }
                Err(e) => {
                    last_err = e;
                }
            }
        }
    }
    Err(last_err)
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

/// Disable DXVA explicitly. A missing shared device alone would let the
/// decoder allocate another D3D11 device on the same failed adapter.
pub fn open_software_video_decoder(codec: VideoCodecKind) -> Result<Box<dyn VideoDecoder>> {
    Ok(Box::new(MfH264Decoder::new_software(codec)?))
}

/// Node D3-Strip：Opt-in 4-Strip 模式门控胶水（默认关闭，保持单实例 `4-Slice` 0 开销、0 行为变更）。
pub fn open_nvenc_with_optin_4strip_gate(
    device: &ID3D11Device,
    opts: crate::nvenc::NvencEncoderOptions,
    is_lan: bool,
) -> Result<OptIn4StripController> {
    OptIn4StripController::new_on_d3d11(device, opts, is_lan)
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

        // Partial-param or AUD-prefixed IRAP must be normalized to strictly start with VPS+SPS+PPS!
        let aud_prefixed = vec![
            0, 0, 0, 1, 0x46, 0x01, 0x10, // AUD (type 35)
            0, 0, 0, 1, 0x40, 0x01, 0xAA, // VPS
            0, 0, 0, 1, 0x42, 0x01, 0xBB, // SPS
            0, 0, 0, 1, 0x26, 0x01, 0xFF, // IDR (missing PPS)
        ];
        let (out3, kf3) = ensure_hevc_idr_has_param_sets(aud_prefixed, true, &mut vps, &mut sps, &mut pps);
        assert!(kf3);
        assert_eq!(&out3[..21], &[
            0, 0, 0, 1, 0x40, 0x01, 0xAA,
            0, 0, 0, 1, 0x42, 0x01, 0xBB,
            0, 0, 0, 1, 0x44, 0x01, 0xCC,
        ]);

        // AV1 OBU_SEQUENCE_HEADER (type=1 -> 0x0A with has_size=1)
        let av1_kf = [0x0Au8, 0x02, 0x11, 0x22, 0x32, 0x01, 0x33];
        let av1_pf = [0x32u8, 0x02, 0x44, 0x55];
        assert!(is_av1_keyframe(&av1_kf));
        assert!(!is_av1_keyframe(&av1_pf));
    }
}
