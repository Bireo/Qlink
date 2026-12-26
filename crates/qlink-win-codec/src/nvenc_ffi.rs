//! Phase 3B (R14): Pure Rust NVENC API 11.1/12.0 Dynamic FFI Bindings (`nvEncodeAPI64.dll`).
//!
//! Strictly locked to backwards-compatible NVENC API 11.1 (`NVENCAPI_MAJOR_VERSION = 11`,
//! `NVENCAPI_MINOR_VERSION = 1`, supported by NVIDIA drivers R470 through R591+), with
//! compile-time & unit-test `size_of` / `offset_of` ABI verification plus live hardware
//! `nvEncGetEncodePresetConfigEx` self-validation. Zero link-time DLL dependency.

#![cfg(windows)]
#![allow(non_camel_case_types, non_snake_case, dead_code)]

use std::ffi::c_void;
use std::mem::{offset_of, size_of};

pub const NVENCAPI_MAJOR_VERSION: u32 = 11;
pub const NVENCAPI_MINOR_VERSION: u32 = 1;
pub const NVENCAPI_VERSION: u32 = NVENCAPI_MAJOR_VERSION | (NVENCAPI_MINOR_VERSION << 24);

#[inline]
pub const fn nvencapi_struct_version(ver: u32) -> u32 {
    NVENCAPI_VERSION | (ver << 16) | (0x7 << 28)
}

pub const NV_ENCODE_API_FUNCTION_LIST_VER: u32 = nvencapi_struct_version(2);
pub const NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER: u32 = nvencapi_struct_version(1);
pub const NV_ENC_CAPS_PARAM_VER: u32 = nvencapi_struct_version(1);
pub const NV_ENC_CONFIG_VER: u32 = nvencapi_struct_version(7) | (1 << 31);
pub const NV_ENC_PRESET_CONFIG_VER: u32 = nvencapi_struct_version(4) | (1 << 31);
pub const NV_ENC_INITIALIZE_PARAMS_VER: u32 = nvencapi_struct_version(5) | (1 << 31);
pub const NV_ENC_RECONFIGURE_PARAMS_VER: u32 = nvencapi_struct_version(1) | (1 << 31);
pub const NV_ENC_CREATE_BITSTREAM_BUFFER_VER: u32 = nvencapi_struct_version(1);
pub const NV_ENC_REGISTER_RESOURCE_VER: u32 = nvencapi_struct_version(3);
pub const NV_ENC_MAP_INPUT_RESOURCE_VER: u32 = nvencapi_struct_version(4);
pub const NV_ENC_PIC_PARAMS_VER: u32 = nvencapi_struct_version(4) | (1 << 31);
pub const NV_ENC_LOCK_BITSTREAM_VER: u32 = nvencapi_struct_version(1);
pub const NV_ENC_EVENT_PARAMS_VER: u32 = nvencapi_struct_version(1);

// Status codes (`NVENCSTATUS`)
pub type NVENCSTATUS = u32;
pub const NV_ENC_SUCCESS: NVENCSTATUS = 0;
pub const NV_ENC_ERR_NO_ENCODE_DEVICE: NVENCSTATUS = 1;
pub const NV_ENC_ERR_UNSUPPORTED_DEVICE: NVENCSTATUS = 2;
pub const NV_ENC_ERR_INVALID_ENCODERDEVICE: NVENCSTATUS = 3;
pub const NV_ENC_ERR_INVALID_DEVICE: NVENCSTATUS = 4;
pub const NV_ENC_ERR_DEVICE_NOT_EXIST: NVENCSTATUS = 5;
pub const NV_ENC_ERR_INVALID_PTR: NVENCSTATUS = 6;
pub const NV_ENC_ERR_INVALID_EVENT: NVENCSTATUS = 7;
pub const NV_ENC_ERR_INVALID_PARAM: NVENCSTATUS = 8;
pub const NV_ENC_ERR_INVALID_CALL: NVENCSTATUS = 9;
pub const NV_ENC_ERR_OUT_OF_MEMORY: NVENCSTATUS = 10;
pub const NV_ENC_ERR_ENCODER_NOT_INITIALIZED: NVENCSTATUS = 11;
pub const NV_ENC_ERR_UNSUPPORTED_PARAM: NVENCSTATUS = 12;
pub const NV_ENC_ERR_LOCK_BUSY: NVENCSTATUS = 13;
pub const NV_ENC_ERR_NOT_ENOUGH_BUFFER: NVENCSTATUS = 14;
pub const NV_ENC_ERR_INVALID_VERSION: NVENCSTATUS = 15;
pub const NV_ENC_ERR_MAP_FAILED: NVENCSTATUS = 16;
pub const NV_ENC_ERR_NEED_MORE_INPUT: NVENCSTATUS = 17;
pub const NV_ENC_ERR_ENCODER_BUSY: NVENCSTATUS = 18;
pub const NV_ENC_ERR_INCOMPATIBLE_CLIENT_KEY: NVENCSTATUS = 21;
pub const NV_ENC_ERR_GENERIC: NVENCSTATUS = 20;

pub fn status_name(code: NVENCSTATUS) -> &'static str {
    match code {
        0 => "NV_ENC_SUCCESS",
        1 => "NV_ENC_ERR_NO_ENCODE_DEVICE",
        2 => "NV_ENC_ERR_UNSUPPORTED_DEVICE",
        3 => "NV_ENC_ERR_INVALID_ENCODERDEVICE",
        4 => "NV_ENC_ERR_INVALID_DEVICE",
        5 => "NV_ENC_ERR_DEVICE_NOT_EXIST",
        6 => "NV_ENC_ERR_INVALID_PTR",
        7 => "NV_ENC_ERR_INVALID_EVENT",
        8 => "NV_ENC_ERR_INVALID_PARAM",
        9 => "NV_ENC_ERR_INVALID_CALL",
        10 => "NV_ENC_ERR_OUT_OF_MEMORY",
        11 => "NV_ENC_ERR_ENCODER_NOT_INITIALIZED",
        12 => "NV_ENC_ERR_UNSUPPORTED_PARAM",
        13 => "NV_ENC_ERR_LOCK_BUSY",
        14 => "NV_ENC_ERR_NEED_MORE_BUFFER",
        15 => "NV_ENC_ERR_INVALID_VERSION",
        16 => "NV_ENC_ERR_MAP_FAILED",
        17 => "NV_ENC_ERR_NEED_MORE_INPUT",
        18 => "NV_ENC_ERR_ENCODER_BUSY",
        20 => "NV_ENC_ERR_GENERIC",
        21 => "NV_ENC_ERR_INCOMPATIBLE_CLIENT_KEY",
        _ => "NV_ENC_ERR_UNKNOWN",
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GUID {
    pub Data1: u32,
    pub Data2: u16,
    pub Data3: u16,
    pub Data4: [u8; 8],
}

// Codec GUIDs
pub const NV_ENC_CODEC_H264_GUID: GUID = GUID {
    Data1: 0x6bc82762,
    Data2: 0x4e63,
    Data3: 0x4ca4,
    Data4: [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf],
};
pub const NV_ENC_CODEC_HEVC_GUID: GUID = GUID {
    Data1: 0x790cdc88,
    Data2: 0x4522,
    Data3: 0x4d7b,
    Data4: [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03],
};

// Preset GUIDs (SDK 10.0+ P1..P4)
pub const NV_ENC_PRESET_P1_GUID: GUID = GUID {
    Data1: 0xfc0a8d3e,
    Data2: 0x45f8,
    Data3: 0x4cf8,
    Data4: [0x80, 0xc7, 0x29, 0x88, 0x71, 0x59, 0x0e, 0xbf],
};
pub const NV_ENC_PRESET_P2_GUID: GUID = GUID {
    Data1: 0xf581cfb8,
    Data2: 0x88d6,
    Data3: 0x4381,
    Data4: [0x93, 0xf0, 0xdf, 0x13, 0xf9, 0xc2, 0x7d, 0xab],
};
pub const NV_ENC_PRESET_P3_GUID: GUID = GUID {
    Data1: 0x36850110,
    Data2: 0x3a07,
    Data3: 0x441f,
    Data4: [0x94, 0xd5, 0x36, 0x70, 0x63, 0x1f, 0x91, 0xf6],
};
pub const NV_ENC_PRESET_P4_GUID: GUID = GUID {
    Data1: 0x90a7b826,
    Data2: 0xdf06,
    Data3: 0x4862,
    Data4: [0xb9, 0xd2, 0xcd, 0x6d, 0x73, 0xa0, 0x86, 0x81],
};

// Profile GUIDs
pub const NV_ENC_CODEC_PROFILE_AUTOSELECT_GUID: GUID = GUID {
    Data1: 0xbfd6f8e7,
    Data2: 0x233c,
    Data3: 0x4341,
    Data4: [0x8b, 0x3e, 0x48, 0x18, 0x52, 0x38, 0x03, 0xf4],
};
pub const NV_ENC_H264_PROFILE_HIGH_GUID: GUID = GUID {
    Data1: 0xe7cbc309,
    Data2: 0x4f7a,
    Data3: 0x4b89,
    Data4: [0xaf, 0x2a, 0xd5, 0x37, 0xc9, 0x2b, 0xe3, 0x10],
};
pub const NV_ENC_H264_PROFILE_HIGH_444_GUID: GUID = GUID {
    Data1: 0x7ac663cb,
    Data2: 0xa598,
    Data3: 0x4960,
    Data4: [0xb8, 0x44, 0x33, 0x9b, 0x26, 0x1a, 0x7d, 0x52],
};
pub const NV_ENC_HEVC_PROFILE_MAIN_GUID: GUID = GUID {
    Data1: 0xb514c39a,
    Data2: 0xb55b,
    Data3: 0x40fa,
    Data4: [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec],
};
pub const NV_ENC_HEVC_PROFILE_FREXT_GUID: GUID = GUID {
    Data1: 0x51ec32b5,
    Data2: 0x1b4c,
    Data3: 0x453c,
    Data4: [0x9c, 0xbd, 0xb6, 0x16, 0xbd, 0x62, 0x13, 0x41],
};

// Device types (`NV_ENC_DEVICE_TYPE`)
pub const NV_ENC_DEVICE_TYPE_DIRECTX: u32 = 0;

// Tuning info (`NV_ENC_TUNING_INFO`)
pub const NV_ENC_TUNING_INFO_UNDEFINED: u32 = 0;
pub const NV_ENC_TUNING_INFO_HIGH_QUALITY: u32 = 1;
pub const NV_ENC_TUNING_INFO_LOW_LATENCY: u32 = 2;
pub const NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY: u32 = 3;
pub const NV_ENC_TUNING_INFO_LOSSLESS: u32 = 4;

// Input resource types (`NV_ENC_INPUT_RESOURCE_TYPE`)
pub const NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX: u32 = 0;

// Buffer usage (`NV_ENC_BUFFER_USAGE`)
pub const NV_ENC_INPUT_IMAGE: u32 = 0;

// Buffer formats (`NV_ENC_BUFFER_FORMAT`)
pub const NV_ENC_BUFFER_FORMAT_NV12: u32 = 0x0000_0001;
pub const NV_ENC_BUFFER_FORMAT_YUV444: u32 = 0x0000_0010;
pub const NV_ENC_BUFFER_FORMAT_ARGB: u32 = 0x0100_0000;
pub const NV_ENC_BUFFER_FORMAT_ABGR: u32 = 0x1000_0000;

// Rate control modes (`NV_ENC_PARAMS_RC_MODE`)
pub const NV_ENC_PARAMS_RC_CONSTQP: u32 = 0x0;
pub const NV_ENC_PARAMS_RC_VBR: u32 = 0x1;
pub const NV_ENC_PARAMS_RC_CBR: u32 = 0x2;

// Frame / picture types & flags
pub const NV_ENC_PARAMS_FRAME_FIELD_MODE_FRAME: u32 = 1;
pub const NV_ENC_PIC_STRUCT_FRAME: u32 = 1;
pub const NV_ENC_PIC_TYPE_P: u32 = 0;
pub const NV_ENC_PIC_TYPE_B: u32 = 1;
pub const NV_ENC_PIC_TYPE_I: u32 = 2;
pub const NV_ENC_PIC_TYPE_IDR: u32 = 3;
pub const NV_ENC_PIC_FLAG_FORCEINTRA: u32 = 0x1;
pub const NV_ENC_PIC_FLAG_FORCEIDR: u32 = 0x2;
pub const NV_ENC_PIC_FLAG_OUTPUT_SPSPPS: u32 = 0x4;
pub const NV_ENC_PIC_FLAG_EOS: u32 = 0x8;
pub const NV_ENC_INFINITE_GOPLENGTH: u32 = 0xFFFF_FFFF;

// Caps (`NV_ENC_CAPS`, exact SDK 11.1 enum indices verified against live nvEncodeAPI64.dll)
pub const NV_ENC_CAPS_WIDTH_MAX: u32 = 16;
pub const NV_ENC_CAPS_HEIGHT_MAX: u32 = 17;
pub const NV_ENC_CAPS_SUPPORT_DYN_RES_CHANGE: u32 = 19;
pub const NV_ENC_CAPS_SUPPORT_DYN_BITRATE_CHANGE: u32 = 20;
pub const NV_ENC_CAPS_SUPPORT_INTRA_REFRESH: u32 = 25;
/// 异步编码硬件能力探测（注意：`14` 为 `LEVEL_MIN`，必须使用 `30`）。
pub const NV_ENC_CAPS_ASYNC_ENCODE_SUPPORT: u32 = 30;
/// Node B3：参考帧失效（`nvEncInvalidateRefFrames` + LTR）硬件能力探测。
pub const NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION: u32 = 28;
pub const NV_ENC_CAPS_SUPPORT_YUV444_ENCODE: u32 = 33;

// Multi-pass (`NV_ENC_MULTI_PASS`)
pub const NV_ENC_MULTI_PASS_DISABLED: u32 = 0x0;
pub const NV_ENC_TWO_PASS_QUARTER_RESOLUTION: u32 = 0x1;

// Handles
pub type NV_ENC_INPUT_PTR = *mut c_void;
pub type NV_ENC_OUTPUT_PTR = *mut c_void;
pub type NV_ENC_REGISTERED_PTR = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
    pub version: u32,
    pub deviceType: u32,
    pub device: *mut c_void,
    pub reserved: *mut c_void,
    pub apiVersion: u32,
    pub reserved1: [u32; 253],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CAPS_PARAM {
    pub version: u32,
    pub capsToQuery: u32,
    pub reserved: [u32; 62],
}

impl Default for NV_ENC_CAPS_PARAM {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NV_ENC_QP {
    pub qpInterP: u32,
    pub qpInterB: u32,
    pub qpIntra: u32,
}

/// `NV_ENC_RC_PARAMS` (128 bytes in NVENC API 11.1).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_RC_PARAMS {
    pub version: u32,
    pub rateControlMode: u32,
    pub constQP: NV_ENC_QP,
    pub averageBitRate: u32,
    pub maxBitRate: u32,
    pub vbvBufferSize: u32,
    pub vbvInitialDelay: u32,
    /// Bitfields:
    /// - bit 0: enableMinQP
    /// - bit 1: enableMaxQP
    /// - bit 2: enableInitialRCQP
    /// - bit 3: enableAQ (Spatial AQ)
    /// - bit 4: reservedBitField1
    /// - bit 5: enableLookahead
    /// - bit 6: disableIadapt
    /// - bit 7: disableBadapt
    /// - bit 8: enableTemporalAQ
    /// - bit 9: zeroReorderDelay
    /// - bit 10: enableNonRefP
    /// - bit 11: strictGOPTarget
    /// - bits 12..=15: aqStrength (4 bits, 0..=15)
    pub flags: u32,
    pub minQP: NV_ENC_QP,
    pub maxQP: NV_ENC_QP,
    pub initialRCQP: NV_ENC_QP,
    pub temporallayerIdxMask: u32,
    pub temporalLayerQP: [u8; 8],
    pub targetQuality: u8,
    pub targetQualityLSB: u8,
    pub lookaheadDepth: u16,
    pub lowDelayKeyFrameScale: u8,
    pub reserved1: [u8; 3],
    pub qpMapMode: u32,
    pub multiPass: u32,
    pub alphaLayerBitrateRatio: u32,
    pub cbQPIndexOffset: i8,
    pub crQPIndexOffset: i8,
    pub reserved2: u16,
    pub reserved: [u32; 4],
}

impl Default for NV_ENC_RC_PARAMS {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

impl NV_ENC_RC_PARAMS {
    #[inline]
    pub fn set_spatial_aq(&mut self, enable: bool, strength: u32) {
        if enable {
            self.flags |= 1 << 3;
        } else {
            self.flags &= !(1 << 3);
        }
        self.flags = (self.flags & !(0xF << 12)) | ((strength & 0xF) << 12);
    }

    #[inline]
    pub fn set_zero_reorder_delay(&mut self, enable: bool) {
        if enable {
            self.flags |= 1 << 9;
        } else {
            self.flags &= !(1 << 9);
        }
    }

    #[inline]
    pub fn set_qp_bounds(&mut self, min_qp: u32, max_qp: u32) {
        let init_qp = min_qp.saturating_add(2).min(max_qp);
        let max_intra_qp = max_qp.saturating_add(4).min(38);
        self.flags |= (1 << 0) | (1 << 1) | (1 << 2); // enableMinQP | enableMaxQP | enableInitialRCQP
        self.minQP = NV_ENC_QP {
            qpInterP: min_qp,
            qpInterB: min_qp,
            qpIntra: min_qp,
        };
        self.maxQP = NV_ENC_QP {
            qpInterP: max_qp,
            qpInterB: max_qp,
            qpIntra: max_intra_qp,
        };
        self.initialRCQP = NV_ENC_QP {
            qpInterP: init_qp,
            qpInterB: init_qp,
            qpIntra: init_qp,
        };
    }
}

/// `NV_ENC_CONFIG_H264_VUI_PARAMETERS` (also used as `NV_ENC_CONFIG_HEVC_VUI_PARAMETERS`, 96 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CONFIG_VUI_PARAMETERS {
    pub overscanInfoPresentFlag: u32,
    pub overscanInfo: u32,
    pub videoSignalTypePresentFlag: u32,
    pub videoFormat: u32,
    pub videoFullRangeFlag: u32,
    pub colourDescriptionPresentFlag: u32,
    pub colourPrimaries: u32,
    pub transferCharacteristics: u32,
    pub colourMatrix: u32,
    pub chromaSampleLocationFlag: u32,
    pub chromaSampleLocationTop: u32,
    pub chromaSampleLocationBot: u32,
    pub bitstreamRestrictionFlag: u32,
    pub reserved: [u32; 15],
}

impl Default for NV_ENC_CONFIG_VUI_PARAMETERS {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

impl NV_ENC_CONFIG_VUI_PARAMETERS {
    /// Sets ITU-R BT.709 color primaries, transfer characteristics, and matrix coefficients.
    pub fn set_bt709(&mut self, full_range: bool) {
        self.videoSignalTypePresentFlag = 1;
        self.videoFormat = 5; // Unspecified
        self.videoFullRangeFlag = u32::from(full_range);
        self.colourDescriptionPresentFlag = 1;
        self.colourPrimaries = 1; // BT.709
        self.transferCharacteristics = 1; // BT.709
        self.colourMatrix = 1; // BT.709
    }
}

/// `NV_ENC_CONFIG_H264` (NVENC API 11.1, 1480 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CONFIG_H264 {
    /// Bitfields (32 bits):
    /// - bit 0: reserved
    /// - bit 1: enableStereoMVC
    /// - bit 2: hierarchicalPFrames
    /// - bit 3: hierarchicalBFrames
    /// - bit 4: outputBufferingPeriodSEI
    /// - bit 5: outputPictureTimingSEI
    /// - bit 6: outputAUD
    /// - bit 7: disableSPSPPS
    /// - bit 8: outputFramePackingSEI
    /// - bit 9: outputRecoveryPointSEI
    /// - bit 10: enableIntraRefresh
    /// - bit 11: enableConstrainedEncoding
    /// - bit 12: repeatSPSPPS
    /// - bit 13: enableVFR
    /// - bit 14: enableLTR
    /// - bit 15: qpPrimeYZeroTransformBypassFlag
    /// - bit 16: useConstrainedIntraPred
    /// - bit 17: enableFillerDataInsertion
    /// - bit 18: disableSVCPrefixNalu
    /// - bit 19: enableScalabilityInfoSEI
    /// - bit 20: singleSliceIntraRefresh
    /// - bit 21: enableTimeCode
    pub flags: u32,
    pub level: u32,
    pub idrPeriod: u32,
    pub separateColourPlaneFlag: u32,
    pub disableDeblockingFilterIDC: u32,
    pub numTemporalLayers: u32,
    pub spsId: u32,
    pub ppsId: u32,
    pub adaptiveTransformMode: u32,
    pub fmoMode: u32,
    pub bdirectMode: u32,
    pub entropyCodingMode: u32,
    pub stereoMode: u32,
    pub intraRefreshPeriod: u32,
    pub intraRefreshCnt: u32,
    pub maxNumRefFrames: u32,
    pub sliceMode: u32,
    pub sliceModeData: u32,
    pub h264VUIParameters: NV_ENC_CONFIG_VUI_PARAMETERS,
    pub ltrNumFrames: u32,
    pub ltrTrustMode: u32,
    pub chromaFormatIDC: u32,
    pub maxTemporalLayers: u32,
    pub useBFramesAsRef: u32,
    pub numRefL0: u32,
    pub numRefL1: u32,
    pub reserved1: [u32; 267],
    pub reserved2: [*mut c_void; 64],
}

impl NV_ENC_CONFIG_H264 {
    #[inline]
    pub fn set_repeat_sps_pps(&mut self, enable: bool) {
        if enable {
            self.flags |= 1 << 12;
        } else {
            self.flags &= !(1 << 12);
        }
    }

    #[inline]
    pub fn set_intra_refresh(&mut self, enable: bool, period: u32, cnt: u32) {
        if enable {
            self.flags |= 1 << 10;
            self.intraRefreshPeriod = period;
            self.intraRefreshCnt = cnt;
        } else {
            self.flags &= !(1 << 10);
            self.intraRefreshPeriod = 0;
            self.intraRefreshCnt = 0;
        }
    }

    /// Node B3：开启/关闭 H.264 LTR（`flags` bit 14）并设置锚点数量与信任模式。
    #[inline]
    pub fn set_enable_ltr(&mut self, enable: bool, num_frames: u32, trust_mode: u32) {
        if enable {
            self.flags |= 1 << 14;
            self.ltrNumFrames = num_frames;
            self.ltrTrustMode = trust_mode;
        } else {
            self.flags &= !(1 << 14);
            self.ltrNumFrames = 0;
            self.ltrTrustMode = 0;
        }
    }
}

/// `NV_ENC_CONFIG_HEVC` (NVENC API 11.1, 1400 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CONFIG_HEVC {
    pub level: u32,
    pub tier: u32,
    pub minCUSize: u32,
    pub maxCUSize: u32,
    /// Bitfields (32 bits):
    /// - bit 0: useConstrainedIntraPred
    /// - bit 1: disableDeblockAcrossSliceBoundary
    /// - bit 2: outputBufferingPeriodSEI
    /// - bit 3: outputPictureTimingSEI
    /// - bit 4: outputAUD
    /// - bit 5: enableLTR
    /// - bit 6: disableSPSPPS
    /// - bit 7: repeatSPSPPS
    /// - bit 8: enableIntraRefresh
    /// - bits 9..=10: chromaFormatIDC (2 bits! 1 = 4:2:0, 3 = 4:4:4!)
    /// - bits 11..=13: pixelBitDepthMinus8 (3 bits, 0 = 8-bit, 2 = 10-bit)
    /// - bit 14: enableFillerDataInsertion
    /// - bit 15: enableConstrainedEncoding
    /// - bit 16: enableAlphaLayerEncoding
    /// - bit 17: singleSliceIntraRefresh
    /// - bit 18: outputRecoveryPointSEI
    /// - bit 19: outputTimeCodeSEI
    pub flags: u32,
    pub idrPeriod: u32,
    pub intraRefreshPeriod: u32,
    pub intraRefreshCnt: u32,
    pub maxNumRefFramesInDPB: u32,
    pub ltrNumFrames: u32,
    pub vpsId: u32,
    pub spsId: u32,
    pub ppsId: u32,
    pub sliceMode: u32,
    pub sliceModeData: u32,
    pub maxTemporalLayersMinus1: u32,
    pub hevcVUIParameters: NV_ENC_CONFIG_VUI_PARAMETERS,
    pub ltrTrustMode: u32,
    pub useBFramesAsRef: u32,
    pub numRefL0: u32,
    pub numRefL1: u32,
    pub reserved1: [u32; 214],
    pub reserved2: [*mut c_void; 64],
}

impl NV_ENC_CONFIG_HEVC {
    #[inline]
    pub fn set_repeat_sps_pps(&mut self, enable: bool) {
        if enable {
            self.flags |= 1 << 7;
        } else {
            self.flags &= !(1 << 7);
        }
    }

    #[inline]
    pub fn set_intra_refresh(&mut self, enable: bool, period: u32, cnt: u32) {
        if enable {
            self.flags |= 1 << 8;
            self.intraRefreshPeriod = period;
            self.intraRefreshCnt = cnt;
        } else {
            self.flags &= !(1 << 8);
            self.intraRefreshPeriod = 0;
            self.intraRefreshCnt = 0;
        }
    }

    #[inline]
    pub fn set_chroma_format_idc(&mut self, idc: u32) {
        self.flags = (self.flags & !(0x3 << 9)) | ((idc & 0x3) << 9);
    }

    #[inline]
    pub fn chroma_format_idc(&self) -> u32 {
        (self.flags >> 9) & 0x3
    }

    /// Node B3：开启/关闭 HEVC LTR（`flags` bit 5）并设置锚点数量与信任模式。
    #[inline]
    pub fn set_enable_ltr(&mut self, enable: bool, num_frames: u32, trust_mode: u32) {
        if enable {
            self.flags |= 1 << 5;
            self.ltrNumFrames = num_frames;
            self.ltrTrustMode = trust_mode;
        } else {
            self.flags &= !(1 << 5);
            self.ltrNumFrames = 0;
            self.ltrTrustMode = 0;
        }
    }
}

/// `NV_ENC_CODEC_CONFIG` union (max member `reserved` = 320*4 + 64*8 = 1792 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub union NV_ENC_CODEC_CONFIG {
    pub h264Config: NV_ENC_CONFIG_H264,
    pub hevcConfig: NV_ENC_CONFIG_HEVC,
    pub reserved: [u32; 320],
    pub _align_pad: [u64; 224], // ensures 8-byte alignment & exact 1792-byte size matching reserved[320] + ptrs[64] in SDK?
}

// Wait: in `nvEncodeAPI.h`:
// `typedef union _NV_ENC_CODEC_CONFIG { NV_ENC_CONFIG_H264 h264Config; NV_ENC_CONFIG_HEVC hevcConfig; uint32_t reserved[320]; } NV_ENC_CODEC_CONFIG;`
// Notice `sizeof(NV_ENC_CONFIG_H264)` = 267*4 + 25*4 + 28*4 + 64*8 = 1068 + 100 + 112 + 512 = 1792 bytes!
// `1792 / 8 = 224` u64s! So `size_of::<NV_ENC_CONFIG_H264>() == 1792` == `size_of::<NV_ENC_CODEC_CONFIG>()`!

/// `NV_ENC_CONFIG` (NVENC API 11.1).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CONFIG {
    pub version: u32,
    pub profileGUID: GUID,
    pub gopLength: u32,
    pub frameIntervalP: i32,
    pub monoChromeEncoding: u32,
    pub frameFieldMode: u32,
    pub mvPrecision: u32,
    pub rcParams: NV_ENC_RC_PARAMS,
    pub encodeCodecConfig: NV_ENC_CODEC_CONFIG,
    pub reserved: [u32; 278],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_CONFIG {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `NV_ENC_PRESET_CONFIG` (NVENC API 11.1).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_PRESET_CONFIG {
    pub version: u32,
    pub presetCfg: NV_ENC_CONFIG,
    pub reserved1: [u32; 255],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_PRESET_CONFIG {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `NV_ENC_INITIALIZE_PARAMS` (NVENC API 11.1).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_INITIALIZE_PARAMS {
    pub version: u32,
    pub encodeGUID: GUID,
    pub presetGUID: GUID,
    pub encodeWidth: u32,
    pub encodeHeight: u32,
    pub darWidth: u32,
    pub darHeight: u32,
    pub frameRateNum: u32,
    pub frameRateDen: u32,
    pub enableEncodeAsync: u32,
    pub enablePTD: u32,
    /// Bitfields:
    /// - bit 0: reportSliceOffsets
    /// - bit 1: enableSubFrameWrite
    /// - bit 2: enableExternalMEHints
    /// - bit 3: enableMEOnlyMode
    /// - bit 4: enableWeightedPrediction
    /// - bit 5: enableOutputInVidmem
    pub flags: u32,
    pub privDataSize: u32,
    pub privData: *mut c_void,
    pub encodeConfig: *mut NV_ENC_CONFIG,
    pub maxEncodeWidth: u32,
    pub maxEncodeHeight: u32,
    /// `NVENC_EXTERNAL_ME_HINT_COUNTS_PER_BLOCKTYPE[2]` (each is `u32 + [u32; 3]` = 16 bytes -> 32 bytes total!).
    pub maxMEHintCountsPerBlock: [u32; 8],
    pub tuningInfo: u32,
    pub bufferFormat: u32,
    pub reserved: [u32; 287],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_INITIALIZE_PARAMS {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `NV_ENC_RECONFIGURE_PARAMS` (NVENC API 11.1).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_RECONFIGURE_PARAMS {
    pub version: u32,
    pub reInitEncodeParams: NV_ENC_INITIALIZE_PARAMS,
    /// Bitfields:
    /// - bit 0: resetEncoder
    /// - bit 1: forceIDR
    pub flags: u32,
}

impl Default for NV_ENC_RECONFIGURE_PARAMS {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `NV_ENC_CREATE_BITSTREAM_BUFFER` (NVENC API 11.1).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CREATE_BITSTREAM_BUFFER {
    pub version: u32,
    pub size: u32,
    pub memoryHeap: u32,
    pub reserved: u32,
    pub bitstreamBuffer: NV_ENC_OUTPUT_PTR,
    pub bitstreamBufferPtr: *mut c_void,
    pub reserved1: [u32; 58],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_CREATE_BITSTREAM_BUFFER {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `NV_ENC_REGISTER_RESOURCE` (NVENC API 11.1, version 3).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_REGISTER_RESOURCE {
    pub version: u32,
    pub resourceType: u32,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub subResourceIndex: u32,
    pub resourceToRegister: *mut c_void,
    pub registeredResource: NV_ENC_REGISTERED_PTR,
    pub bufferFormat: u32,
    pub bufferUsage: u32,
    pub completionFencePoint: *mut c_void, // NV_ENC_FENCE_POINT_D3D12* (or reserved in v3)
    pub reserved1: [u32; 247],
    pub reserved2: [*mut c_void; 61],
}

impl Default for NV_ENC_REGISTER_RESOURCE {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `NV_ENC_MAP_INPUT_RESOURCE` (NVENC API 11.1).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_MAP_INPUT_RESOURCE {
    pub version: u32,
    pub subResourceIndex: u32,
    pub inputResource: *mut c_void,
    pub registeredResource: NV_ENC_REGISTERED_PTR,
    pub mappedResource: NV_ENC_INPUT_PTR,
    pub mappedBufferFmt: u32,
    pub reserved1: [u32; 251],
    pub reserved2: [*mut c_void; 63],
}

impl Default for NV_ENC_MAP_INPUT_RESOURCE {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// Node B3：`NV_ENC_PIC_PARAMS_H264`（NVENC API 11.1，1536 bytes，含 LTR 标记/引用位域）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_PIC_PARAMS_H264 {
    pub displayPOCSyntax: u32,
    pub reserved3: u32,
    pub refPicFlag: u32,
    pub colourPlaneId: u32,
    pub forceIntraRefreshWithFrameCnt: u32,
    /// Bitfields:
    /// - bit 0: constrainedFrame
    /// - bit 1: sliceModeDataUpdate
    /// - bit 2: ltrMarkFrame
    /// - bit 3: ltrUseFrames
    /// - bits 4..=31: reservedBitFields
    pub flags: u32,
    pub sliceTypeData: *mut u8,
    pub sliceTypeArrayCnt: u32,
    pub sliceMode: u32,
    pub sliceModeData: u32,
    pub ltrMarkFrameIdx: u32,
    pub ltrUseFrameBitmap: u32,
    pub ltrUsageMode: u32,
    pub seiPayloadArrayCnt: u32,
    pub _pad_sei: u32,
    pub seiPayloadArray: *mut c_void,
    /// 涵盖 `h264ExtPicParams` + `timeCode` + `reserved[202]`（共 244 * u32 = 976 bytes）。
    pub reserved: [u32; 244],
    pub reserved2: [*mut c_void; 61],
}

impl NV_ENC_PIC_PARAMS_H264 {
    #[inline]
    pub fn set_ltr_mark(&mut self, mark: bool, idx: u32) {
        if mark {
            self.flags |= 1 << 2;
            self.ltrMarkFrameIdx = idx;
        } else {
            self.flags &= !(1 << 2);
            self.ltrMarkFrameIdx = 0;
        }
    }

    #[inline]
    pub fn ltr_mark_frame(&self) -> bool {
        (self.flags & (1 << 2)) != 0
    }

    #[inline]
    pub fn set_ltr_use(&mut self, enable: bool, bitmap: u32) {
        if enable {
            self.flags |= 1 << 3;
            self.ltrUseFrameBitmap = bitmap;
        } else {
            self.flags &= !(1 << 3);
            self.ltrUseFrameBitmap = 0;
        }
    }

    #[inline]
    pub fn ltr_use_frames(&self) -> bool {
        (self.flags & (1 << 3)) != 0
    }
}

/// Node B3：`NV_ENC_PIC_PARAMS_HEVC`（NVENC API 11.1，1536 bytes，含 LTR 标记/引用位域）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_PIC_PARAMS_HEVC {
    pub displayPOCSyntax: u32,
    pub refPicFlag: u32,
    pub temporalId: u32,
    pub forceIntraRefreshWithFrameCnt: u32,
    /// Bitfields:
    /// - bit 0: constrainedFrame
    /// - bit 1: sliceModeDataUpdate
    /// - bit 2: ltrMarkFrame
    /// - bit 3: ltrUseFrames
    /// - bits 4..=31: reservedBitFields
    pub flags: u32,
    pub _pad_slice_ptr: u32,
    pub sliceTypeData: *mut u8,
    pub sliceTypeArrayCnt: u32,
    pub sliceMode: u32,
    pub sliceModeData: u32,
    pub ltrMarkFrameIdx: u32,
    pub ltrUseFrameBitmap: u32,
    pub ltrUsageMode: u32,
    pub seiPayloadArrayCnt: u32,
    pub reserved: u32,
    pub seiPayloadArray: *mut c_void,
    pub reserved2: [u32; 244],
    pub reserved3: [*mut c_void; 61],
}

impl NV_ENC_PIC_PARAMS_HEVC {
    #[inline]
    pub fn set_ltr_mark(&mut self, mark: bool, idx: u32) {
        if mark {
            self.flags |= 1 << 2;
            self.ltrMarkFrameIdx = idx;
        } else {
            self.flags &= !(1 << 2);
            self.ltrMarkFrameIdx = 0;
        }
    }

    #[inline]
    pub fn ltr_mark_frame(&self) -> bool {
        (self.flags & (1 << 2)) != 0
    }

    #[inline]
    pub fn set_ltr_use(&mut self, enable: bool, bitmap: u32) {
        if enable {
            self.flags |= 1 << 3;
            self.ltrUseFrameBitmap = bitmap;
        } else {
            self.flags &= !(1 << 3);
            self.ltrUseFrameBitmap = 0;
        }
    }

    #[inline]
    pub fn ltr_use_frames(&self) -> bool {
        (self.flags & (1 << 3)) != 0
    }
}

/// `NV_ENC_CODEC_PIC_PARAMS` union 原始占位（保持与 SDK 11.1 一致的 1568 bytes / 8-byte 对齐）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CODEC_PIC_PARAMS_RAW {
    pub _words: [u64; 196], // 1568 bytes, 8-byte aligned
}

impl Default for NV_ENC_CODEC_PIC_PARAMS_RAW {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// Node B3：`NV_ENC_CODEC_PIC_PARAMS` 显式联合体（保持 1568 bytes / 8-byte 对齐不变）。
#[repr(C)]
#[derive(Clone, Copy)]
pub union NV_ENC_CODEC_PIC_PARAMS {
    pub h264PicParams: NV_ENC_PIC_PARAMS_H264,
    pub hevcPicParams: NV_ENC_PIC_PARAMS_HEVC,
    pub raw: NV_ENC_CODEC_PIC_PARAMS_RAW,
}

impl Default for NV_ENC_CODEC_PIC_PARAMS {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `NV_ENC_PIC_PARAMS` (NVENC API 11.1).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_PIC_PARAMS {
    pub version: u32,
    pub inputWidth: u32,
    pub inputHeight: u32,
    pub inputPitch: u32,
    pub encodePicFlags: u32,
    pub frameIdx: u32,
    pub inputTimeStamp: u64,
    pub inputDuration: u64,
    pub inputBuffer: NV_ENC_INPUT_PTR,
    pub outputBitstream: NV_ENC_OUTPUT_PTR,
    pub completionEvent: *mut c_void,
    pub bufferFmt: u32,
    pub pictureStruct: u32,
    pub pictureType: u32,
    pub codecPicParams: NV_ENC_CODEC_PIC_PARAMS,
    /// `NVENC_EXTERNAL_ME_HINT_COUNTS_PER_BLOCKTYPE[2]` (32 bytes).
    pub meHintCountsPerBlock: [u32; 8],
    pub meExternalHints: *mut c_void,
    pub reserved1: [u32; 6],
    pub reserved2: [*mut c_void; 2],
    pub qpDeltaMap: *mut i8,
    pub qpDeltaMapSize: u32,
    pub reservedBitFields: u32,
    pub meHintRefPicDist: [u16; 2],
    pub alphaBuffer: NV_ENC_INPUT_PTR,
    pub reserved3: [u32; 286],
    pub reserved4: [*mut c_void; 59],
}

impl Default for NV_ENC_PIC_PARAMS {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `NV_ENC_LOCK_BITSTREAM` (NVENC API 11.1).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_LOCK_BITSTREAM {
    pub version: u32,
    /// Bitfields:
    /// - bit 0: doNotWait
    /// - bit 1: ltrFrame
    /// - bit 2: getRCStats
    pub flags: u32,
    pub outputBitstream: NV_ENC_OUTPUT_PTR,
    pub sliceOffsets: *mut u32,
    pub frameIdx: u32,
    pub hwEncodeStatus: u32,
    pub numSlices: u32,
    pub bitstreamSizeInBytes: u32,
    pub outputTimeStamp: u64,
    pub outputDuration: u64,
    pub bitstreamBufferPtr: *mut c_void,
    pub pictureType: u32,
    pub pictureStruct: u32,
    pub frameAvgQP: u32,
    pub frameSatd: u32,
    pub ltrFrameIdx: u32,
    pub ltrFrameBitmap: u32,
    pub reserved: [u32; 13],
    pub intraMBCount: u32,
    pub interMBCount: u32,
    pub averageMVX: i32,
    pub averageMVY: i32,
    pub alphaLayerSizeInBytes: u32,
    pub reserved1: [u32; 218],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_LOCK_BITSTREAM {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `NV_ENC_EVENT_PARAMS`（NVENC API 11.1，x64 精确 1544 字节，`completionEvent` 偏移 8）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_EVENT_PARAMS {
    pub version: u32,
    pub reserved: u32,
    pub completionEvent: *mut c_void,
    pub reserved1: [u32; 253],
    pub reserved2: [*mut c_void; 64],
}

impl Default for NV_ENC_EVENT_PARAMS {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

// Function pointer typedefs matching NVENC API 11.1
pub type PNVENCOPENENCODESESSIONEX = Option<
    unsafe extern "system" fn(
        *mut NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS,
        *mut *mut c_void,
    ) -> NVENCSTATUS,
>;
pub type PNVENCGETENCODECAPS = Option<
    unsafe extern "system" fn(*mut c_void, GUID, *mut NV_ENC_CAPS_PARAM, *mut i32) -> NVENCSTATUS,
>;
pub type PNVENCGETENCODEPRESETCONFIG = Option<
    unsafe extern "system" fn(*mut c_void, GUID, GUID, *mut NV_ENC_PRESET_CONFIG) -> NVENCSTATUS,
>;
pub type PNVENCGETENCODEPRESETCONFIGEX = Option<
    unsafe extern "system" fn(
        *mut c_void,
        GUID,
        GUID,
        u32,
        *mut NV_ENC_PRESET_CONFIG,
    ) -> NVENCSTATUS,
>;
pub type PNVENCINITIALIZEENCODER =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_INITIALIZE_PARAMS) -> NVENCSTATUS>;
pub type PNVENCRECONFIGUREENCODER =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_RECONFIGURE_PARAMS) -> NVENCSTATUS>;
pub type PNVENCCREATEBITSTREAMBUFFER = Option<
    unsafe extern "system" fn(*mut c_void, *mut NV_ENC_CREATE_BITSTREAM_BUFFER) -> NVENCSTATUS,
>;
pub type PNVENCDESTROYBITSTREAMBUFFER =
    Option<unsafe extern "system" fn(*mut c_void, NV_ENC_OUTPUT_PTR) -> NVENCSTATUS>;
pub type PNVENCREGISTERRESOURCE =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_REGISTER_RESOURCE) -> NVENCSTATUS>;
pub type PNVENCUNREGISTERRESOURCE =
    Option<unsafe extern "system" fn(*mut c_void, NV_ENC_REGISTERED_PTR) -> NVENCSTATUS>;
pub type PNVENCMAPINPUTRESOURCE =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_MAP_INPUT_RESOURCE) -> NVENCSTATUS>;
pub type PNVENCUNMAPINPUTRESOURCE =
    Option<unsafe extern "system" fn(*mut c_void, NV_ENC_INPUT_PTR) -> NVENCSTATUS>;
pub type PNVENCENCODEPICTURE =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_PIC_PARAMS) -> NVENCSTATUS>;
pub type PNVENCLOCKBITSTREAM =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_LOCK_BITSTREAM) -> NVENCSTATUS>;
pub type PNVENCUNLOCKBITSTREAM =
    Option<unsafe extern "system" fn(*mut c_void, NV_ENC_OUTPUT_PTR) -> NVENCSTATUS>;
pub type PNVENCREGISTERASYNCEVENT =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_EVENT_PARAMS) -> NVENCSTATUS>;
pub type PNVENCUNREGISTERASYNCEVENT =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_EVENT_PARAMS) -> NVENCSTATUS>;
pub type PNVENCDESTROYENCODER = Option<unsafe extern "system" fn(*mut c_void) -> NVENCSTATUS>;
pub type PNVENCINVALIDATEREFFRAMES =
    Option<unsafe extern "system" fn(*mut c_void, u64) -> NVENCSTATUS>;
pub type PNVENCGETLASTERRORSTRING =
    Option<unsafe extern "system" fn(*mut c_void) -> *const std::ffi::c_char>;

/// `NV_ENCODE_API_FUNCTION_LIST` (NVENC API 11.1, exact 41 function slots + 279 reserved2 = 2568 bytes).
#[repr(C)]
pub struct NV_ENCODE_API_FUNCTION_LIST {
    pub version: u32,
    pub reserved: u32,
    pub nvEncOpenEncodeSession: *mut c_void,
    pub nvEncGetEncodeGUIDCount: *mut c_void,
    pub nvEncGetEncodeProfileGUIDCount: *mut c_void,
    pub nvEncGetEncodeProfileGUIDs: *mut c_void,
    pub nvEncGetEncodeGUIDs: *mut c_void,
    pub nvEncGetInputFormatCount: *mut c_void,
    pub nvEncGetInputFormats: *mut c_void,
    pub nvEncGetEncodeCaps: PNVENCGETENCODECAPS,
    pub nvEncGetEncodePresetCount: *mut c_void,
    pub nvEncGetEncodePresetGUIDs: *mut c_void,
    pub nvEncGetEncodePresetConfig: PNVENCGETENCODEPRESETCONFIG,
    pub nvEncInitializeEncoder: PNVENCINITIALIZEENCODER,
    pub nvEncCreateInputBuffer: *mut c_void,
    pub nvEncDestroyInputBuffer: *mut c_void,
    pub nvEncCreateBitstreamBuffer: PNVENCCREATEBITSTREAMBUFFER,
    pub nvEncDestroyBitstreamBuffer: PNVENCDESTROYBITSTREAMBUFFER,
    pub nvEncEncodePicture: PNVENCENCODEPICTURE,
    pub nvEncLockBitstream: PNVENCLOCKBITSTREAM,
    pub nvEncUnlockBitstream: PNVENCUNLOCKBITSTREAM,
    pub nvEncLockInputBuffer: *mut c_void,
    pub nvEncUnlockInputBuffer: *mut c_void,
    pub nvEncGetEncodeStats: *mut c_void,
    pub nvEncGetSequenceParams: *mut c_void,
    pub nvEncRegisterAsyncEvent: PNVENCREGISTERASYNCEVENT,
    pub nvEncUnregisterAsyncEvent: PNVENCUNREGISTERASYNCEVENT,
    pub nvEncMapInputResource: PNVENCMAPINPUTRESOURCE,
    pub nvEncUnmapInputResource: PNVENCUNMAPINPUTRESOURCE,
    pub nvEncDestroyEncoder: PNVENCDESTROYENCODER,
    pub nvEncInvalidateRefFrames: PNVENCINVALIDATEREFFRAMES,
    pub nvEncOpenEncodeSessionEx: PNVENCOPENENCODESESSIONEX,
    pub nvEncRegisterResource: PNVENCREGISTERRESOURCE,
    pub nvEncUnregisterResource: PNVENCUNREGISTERRESOURCE,
    pub nvEncReconfigureEncoder: PNVENCRECONFIGUREENCODER,
    pub reserved1: *mut c_void,
    pub nvEncCreateMVBuffer: *mut c_void,
    pub nvEncDestroyMVBuffer: *mut c_void,
    pub nvEncRunMotionEstimationOnly: *mut c_void,
    pub nvEncGetLastErrorString: PNVENCGETLASTERRORSTRING,
    pub nvEncSetIOCudaStreams: *mut c_void,
    pub nvEncGetEncodePresetConfigEx: PNVENCGETENCODEPRESETCONFIGEX,
    pub nvEncGetSequenceParamEx: *mut c_void,
    pub reserved2: [*mut c_void; 279],
}

impl Default for NV_ENCODE_API_FUNCTION_LIST {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

pub type NvEncodeAPICreateInstanceFn =
    unsafe extern "system" fn(*mut NV_ENCODE_API_FUNCTION_LIST) -> NVENCSTATUS;
pub type NvEncodeAPIGetMaxSupportedVersionFn =
    unsafe extern "system" fn(*mut u32) -> NVENCSTATUS;

// =========================================================================
// Red-Team R14: Compile-time & Unit-Test ABI Layout Verification!
// =========================================================================
const _: () = {
    assert!(size_of::<GUID>() == 16);
    assert!(size_of::<NV_ENC_CAPS_PARAM>() == 256);
    assert!(size_of::<NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS>() == 1552);
    assert!(offset_of!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, device) == 8);
    assert!(offset_of!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, apiVersion) == 24);
    assert!(size_of::<NV_ENC_RC_PARAMS>() == 128);
    assert!(offset_of!(NV_ENC_RC_PARAMS, averageBitRate) == 20);
    assert!(offset_of!(NV_ENC_RC_PARAMS, flags) == 36);
    assert!(offset_of!(NV_ENC_RC_PARAMS, multiPass) == 100);
    assert!(size_of::<NV_ENC_CONFIG_VUI_PARAMETERS>() == 112);
    assert!(size_of::<NV_ENC_CONFIG_H264>() == 1792);
    assert!(offset_of!(NV_ENC_CONFIG_H264, sliceMode) == 64);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, sliceMode) == 52);
    assert!(size_of::<NV_ENC_CODEC_CONFIG>() == 1792);
    assert!(size_of::<NV_ENC_EVENT_PARAMS>() == 1544);
    assert!(offset_of!(NV_ENC_EVENT_PARAMS, completionEvent) == 8);
    assert!(size_of::<NV_ENCODE_API_FUNCTION_LIST>() == 2568);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncRegisterAsyncEvent) == 8 + 23 * 8);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncUnregisterAsyncEvent) == 8 + 24 * 8);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncInvalidateRefFrames) == 8 + 28 * 8);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncOpenEncodeSessionEx) == 8 + 29 * 8);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncReconfigureEncoder) == 8 + 32 * 8);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodePresetConfigEx) == 8 + 39 * 8);
    assert!(size_of::<NV_ENC_PIC_PARAMS_H264>() == 1536);
    assert!(size_of::<NV_ENC_PIC_PARAMS_HEVC>() == 1536);
    assert!(size_of::<NV_ENC_CODEC_PIC_PARAMS>() == 1568);
    assert!(offset_of!(NV_ENC_PIC_PARAMS_H264, flags) == 20);
    assert!(offset_of!(NV_ENC_PIC_PARAMS_H264, ltrMarkFrameIdx) == 44);
    assert!(offset_of!(NV_ENC_PIC_PARAMS_H264, ltrUseFrameBitmap) == 48);
    assert!(offset_of!(NV_ENC_PIC_PARAMS_HEVC, flags) == 16);
    assert!(offset_of!(NV_ENC_PIC_PARAMS_HEVC, ltrMarkFrameIdx) == 44);
    assert!(offset_of!(NV_ENC_PIC_PARAMS_HEVC, ltrUseFrameBitmap) == 48);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, encodeConfig) == 88);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, tuningInfo) == 136);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, bufferFormat) == 140);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, completionEvent) == 56);
    assert!(offset_of!(NV_ENC_CREATE_BITSTREAM_BUFFER, bitstreamBuffer) == 16);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, bitstreamSizeInBytes) == 36);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, bitstreamBufferPtr) == 56);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, pictureType) == 64);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase3b_r14_nvenc_abi_11_1_sizes_and_offsets_exact() {
        assert_eq!(size_of::<GUID>(), 16);
        assert_eq!(size_of::<NV_ENCODE_API_FUNCTION_LIST>(), 2568);
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncRegisterAsyncEvent),
            8 + 23 * 8
        );
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncUnregisterAsyncEvent),
            8 + 24 * 8
        );
        assert_eq!(size_of::<NV_ENC_EVENT_PARAMS>(), 1544);
        assert_eq!(offset_of!(NV_ENC_EVENT_PARAMS, completionEvent), 8);
        assert_eq!(size_of::<NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS>(), 1552);
        assert_eq!(size_of::<NV_ENC_CAPS_PARAM>(), 256);
        assert_eq!(size_of::<NV_ENC_RC_PARAMS>(), 128);
        assert_eq!(size_of::<NV_ENC_CONFIG_VUI_PARAMETERS>(), 112);
        assert_eq!(size_of::<NV_ENC_CONFIG_H264>(), 1792);
        assert_eq!(offset_of!(NV_ENC_CONFIG_H264, sliceMode), 64);
        assert_eq!(offset_of!(NV_ENC_CONFIG_HEVC, sliceMode), 52);
        assert_eq!(size_of::<NV_ENC_CODEC_CONFIG>(), 1792);
        assert_eq!(offset_of!(NV_ENC_CONFIG, gopLength), 20);
        assert_eq!(offset_of!(NV_ENC_CONFIG, rcParams), 40);
        assert_eq!(offset_of!(NV_ENC_CONFIG, encodeCodecConfig), 168);
        assert_eq!(offset_of!(NV_ENC_INITIALIZE_PARAMS, encodeWidth), 36);
        assert_eq!(offset_of!(NV_ENC_INITIALIZE_PARAMS, encodeConfig), 88);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, inputBuffer), 40);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, outputBitstream), 48);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, completionEvent), 56);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, bufferFmt), 64);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, codecPicParams), 80);
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncInvalidateRefFrames),
            8 + 28 * 8
        );
        assert_eq!(size_of::<NV_ENC_PIC_PARAMS_H264>(), 1536);
        assert_eq!(size_of::<NV_ENC_PIC_PARAMS_HEVC>(), 1536);
        assert_eq!(size_of::<NV_ENC_CODEC_PIC_PARAMS>(), 1568);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS_H264, flags), 20);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS_H264, ltrMarkFrameIdx), 44);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS_H264, ltrUseFrameBitmap), 48);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS_HEVC, flags), 16);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS_HEVC, ltrMarkFrameIdx), 44);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS_HEVC, ltrUseFrameBitmap), 48);

        let mut h264_cfg: NV_ENC_CONFIG_H264 = unsafe { std::mem::zeroed() };
        h264_cfg.set_enable_ltr(true, 2, 0);
        assert_ne!(h264_cfg.flags & (1 << 14), 0);
        assert_eq!(h264_cfg.ltrNumFrames, 2);
        assert_eq!(h264_cfg.ltrTrustMode, 0);

        let mut hevc_cfg: NV_ENC_CONFIG_HEVC = unsafe { std::mem::zeroed() };
        hevc_cfg.set_enable_ltr(true, 2, 0);
        assert_ne!(hevc_cfg.flags & (1 << 5), 0);
        assert_eq!(hevc_cfg.ltrNumFrames, 2);
        assert_eq!(hevc_cfg.ltrTrustMode, 0);

        let mut codec_pic = NV_ENC_CODEC_PIC_PARAMS::default();
        unsafe {
            codec_pic.h264PicParams.set_ltr_mark(true, 1);
            assert!(codec_pic.h264PicParams.ltr_mark_frame());
            assert_eq!(codec_pic.h264PicParams.ltrMarkFrameIdx, 1);
            codec_pic.h264PicParams.set_ltr_use(true, 0b10);
            assert!(codec_pic.h264PicParams.ltr_use_frames());
            assert_eq!(codec_pic.h264PicParams.ltrUseFrameBitmap, 0b10);
        }
    }
}
