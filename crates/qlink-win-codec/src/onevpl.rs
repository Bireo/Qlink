//! 原生 Intel oneVPL / MediaSDK D3D11 零拷贝低延迟硬件视频编码后端（Node D1）。
//!
//! - 顺序动态探测 `libvpl.dll` → `libmfx-gen.dll` → `libmfxhw64.dll`（纯 `LoadLibraryW` + `GetProcAddress`）；
//! - 完整定义 `#[repr(C)]` / `#[repr(C, packed(4))]` `mfx*` C ABI 结构体并附 `size_of`/`offset_of` 单元测试；
//! - 校验输入 `ID3D11Device` 对应 DXGI 适配器 `VendorId == 0x8086`（Intel），绑定 `MFX_HANDLE_D3D11_DEVICE`；
//! - 配置 `AsyncDepth = 1`、`GopRefDist = 1`（零 B 帧）、`IOPattern = MFX_IOPATTERN_IN_VIDEO_MEMORY`（`0x01`）、
//!   `MFX_RATECONTROL_CBR` / `VBR` 及 `MFXVideoENCODE_Reset` 无重建毫秒级调码率；
//! - **GAP-02 内部惰性回落闭环**：DLL 全缺失、初始化异常、首帧 `> 30 ms` 超时或驱动运行时报错时，
//!   同步释放 oneVPL 句柄并懒初始化同设备 `MfDualSlotEncoder`，当场完成编码返回 `Ok(packets)`（0 丢帧无感切换）。

#![cfg(windows)]
#![allow(non_camel_case_types, non_snake_case, dead_code)]

use crate::codec::{
    ensure_hevc_idr_has_param_sets, open_mf_dual_slot_fallback, MfDualSlotEncoder,
    VideoCodecKind, VideoEncoder,
};
use crate::mf_h264::{ensure_idr_has_sps_pps, EncodedPacket};
use anyhow::{anyhow, bail, ensure, Result};
use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::ptr::null_mut;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{s, Interface, PCWSTR};
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

pub const INTEL_VENDOR_ID: u32 = 0x8086;
pub const ONEVPL_FIRST_FRAME_TIMEOUT_MS: u64 = 30;
const ONEVPL_STEADY_SYNC_TIMEOUT_MS: u32 = 120;

/// Intel oneVPL / MediaSDK 动态库按规范探测顺序。
pub const ONEVPL_DLL_CANDIDATES: [&str; 3] = ["libvpl.dll", "libmfx-gen.dll", "libmfxhw64.dll"];

// ============================================================================
// Intel oneVPL / MediaSDK C ABI 基础类型、常量与结构体定义（Win64 布局）
// ============================================================================

pub type mfxU8 = u8;
pub type mfxI8 = i8;
pub type mfxU16 = u16;
pub type mfxI16 = i16;
pub type mfxU32 = u32;
pub type mfxI32 = i32;
pub type mfxU64 = u64;
pub type mfxI64 = i64;
pub type mfxF32 = f32;
pub type mfxF64 = f64;
pub type mfxHDL = *mut c_void;
pub type mfxMemId = *mut c_void;
pub type mfxStatus = i32;
pub type mfxIMPL = i32;
pub type mfxSession = *mut c_void;
pub type mfxLoader = *mut c_void;
pub type mfxConfig = *mut c_void;
pub type mfxSyncPoint = *mut c_void;

pub const MFX_ERR_NONE: mfxStatus = 0;
pub const MFX_ERR_UNKNOWN: mfxStatus = -1;
pub const MFX_ERR_UNSUPPORTED: mfxStatus = -3;
pub const MFX_ERR_MORE_DATA: mfxStatus = -10;
pub const MFX_ERR_MORE_SURFACE: mfxStatus = -11;
pub const MFX_ERR_DEVICE_FAILED: mfxStatus = -17;
pub const MFX_WRN_IN_EXECUTION: mfxStatus = 5;
pub const MFX_WRN_PARTIAL_ACCELERATION: mfxStatus = 4;
pub const MFX_WRN_VALUE_NOT_CHANGED: mfxStatus = 7;

pub const MFX_IMPL_AUTO: mfxIMPL = 0x0000;
pub const MFX_IMPL_HARDWARE: mfxIMPL = 0x0002;
pub const MFX_IMPL_HARDWARE_ANY: mfxIMPL = 0x0004;
pub const MFX_IMPL_VIA_D3D11: mfxIMPL = 0x0400;
pub const MFX_IMPL_TYPE_HARDWARE: u32 = 2;

pub const MFX_HANDLE_D3D11_DEVICE: u32 = 3;

pub const MFX_IOPATTERN_IN_VIDEO_MEMORY: u16 = 0x01;
pub const MFX_IOPATTERN_IN_SYSTEM_MEMORY: u16 = 0x02;

pub const MFX_TARGETUSAGE_BEST_SPEED: u16 = 7;
pub const MFX_TARGETUSAGE_BALANCED: u16 = 4;

pub const MFX_RATECONTROL_CBR: u16 = 1;
pub const MFX_RATECONTROL_VBR: u16 = 2;

pub const MFX_CHROMAFORMAT_YUV420: u16 = 1;
pub const MFX_PICSTRUCT_PROGRESSIVE: u16 = 1;

pub const MFX_CODINGOPTION_ON: u16 = 0x0010;
pub const MFX_CODINGOPTION_OFF: u16 = 0x0020;

pub const MFX_FRAMETYPE_I: u16 = 0x0001;
pub const MFX_FRAMETYPE_REF: u16 = 0x0040;
pub const MFX_FRAMETYPE_IDR: u16 = 0x0080;

pub const MFX_VARIANT_TYPE_U32: u32 = 5;
pub const MFX_VARIANT_TYPE_PTR: u32 = 11;

#[inline]
pub const fn mfx_make_fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

pub const MFX_CODEC_AVC: u32 = mfx_make_fourcc(b'A', b'V', b'C', b' ');
pub const MFX_CODEC_HEVC: u32 = mfx_make_fourcc(b'H', b'E', b'V', b'C');
pub const MFX_CODEC_AV1: u32 = mfx_make_fourcc(b'A', b'V', b'1', b' ');
pub const MFX_FOURCC_NV12: u32 = mfx_make_fourcc(b'N', b'V', b'1', b'2');
pub const MFX_EXTBUFF_CODING_OPTION: u32 = mfx_make_fourcc(b'C', b'D', b'O', b'P');

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct mfxVersion {
    pub Major: mfxU16,
    pub Minor: mfxU16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct mfxStructVersion {
    pub Minor: mfxU16,
    pub Major: mfxU16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct mfxExtBuffer {
    pub BufferId: mfxU32,
    pub BufferSz: mfxU32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct mfxI16Pair {
    pub x: mfxI16,
    pub y: mfxI16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct mfxFrameId {
    pub TemporalId: mfxU16,
    pub PriorityId: mfxU16,
    pub DependencyId: mfxU16,
    pub QualityId: mfxU16,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct mfxFrameInfo {
    pub reserved: [mfxU32; 4],
    pub reserved4: mfxU16,
    pub BitDepthLuma: mfxU16,
    pub BitDepthChroma: mfxU16,
    pub Shift: mfxU16,
    pub FrameId: mfxFrameId,
    pub FourCC: mfxU32,
    pub Width: mfxU16,
    pub Height: mfxU16,
    pub CropX: mfxU16,
    pub CropY: mfxU16,
    pub CropW: mfxU16,
    pub CropH: mfxU16,
    pub FrameRateExtN: mfxU32,
    pub FrameRateExtD: mfxU32,
    pub reserved3: mfxU16,
    pub AspectRatioW: mfxU16,
    pub AspectRatioH: mfxU16,
    pub PicStruct: mfxU16,
    pub ChromaFormat: mfxU16,
    pub reserved2: mfxU16,
}

impl Default for mfxFrameInfo {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct mfxInfoMFX {
    pub reserved: [mfxU32; 7],
    pub LowPower: mfxU16,
    pub BRCParamMultiplier: mfxU16,
    pub FrameInfo: mfxFrameInfo,
    pub CodecId: mfxU32,
    pub CodecProfile: mfxU16,
    pub CodecLevel: mfxU16,
    pub NumThread: mfxU16,
    pub TargetUsage: mfxU16,
    pub GopPicSize: mfxU16,
    pub GopRefDist: mfxU16,
    pub GopOptFlag: mfxU16,
    pub IdrInterval: mfxU16,
    pub RateControlMethod: mfxU16,
    pub InitialDelayInKB: mfxU16,
    pub BufferSizeInKB: mfxU16,
    pub TargetKbps: mfxU16,
    pub MaxKbps: mfxU16,
    pub NumSlice: mfxU16,
    pub NumRefFrame: mfxU16,
    pub EncodedOrder: mfxU16,
}

impl Default for mfxInfoMFX {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct mfxInfoVPP {
    pub reserved: [mfxU32; 8],
    pub In: mfxFrameInfo,
    pub Out: mfxFrameInfo,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union mfxVideoParamUnion {
    pub mfx: mfxInfoMFX,
    pub vpp: mfxInfoVPP,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct mfxVideoParam {
    pub AllocId: mfxU32,
    pub reserved: [mfxU32; 2],
    pub reserved3: mfxU16,
    pub AsyncDepth: mfxU16,
    pub inner: mfxVideoParamUnion,
    pub Protected: mfxU16,
    pub IOPattern: mfxU16,
    pub ExtParam: *mut *mut mfxExtBuffer,
    pub NumExtParam: mfxU16,
    pub reserved2: mfxU16,
}

impl Default for mfxVideoParam {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct mfxExtCodingOption {
    pub Header: mfxExtBuffer,
    pub reserved1: mfxU16,
    pub RateDistortionOpt: mfxU16,
    pub MECostType: mfxU16,
    pub MESearchType: mfxU16,
    pub MVSearchWindow: mfxI16Pair,
    pub EndOfSequence: mfxU16,
    pub FramePicture: mfxU16,
    pub CAVLC: mfxU16,
    pub reserved2: [mfxU16; 2],
    pub RecoveryPointSEI: mfxU16,
    pub ViewOutput: mfxU16,
    pub NalHrdConformance: mfxU16,
    pub SingleSeiNalUnit: mfxU16,
    pub VuiVclHrdParameters: mfxU16,
    pub RefPicListReordering: mfxU16,
    pub ResetRefList: mfxU16,
    pub RefPicMarkRep: mfxU16,
    pub FieldOutput: mfxU16,
    pub IntraPredBlockSize: mfxU16,
    pub InterPredBlockSize: mfxU16,
    pub MVPrecision: mfxU16,
    pub MaxDecFrameBuffering: mfxU16,
    pub AUDelimiter: mfxU16,
    pub EndOfStream: mfxU16,
    pub PicTimingSEI: mfxU16,
    pub VuiNalHrdParameters: mfxU16,
}

impl Default for mfxExtCodingOption {
    fn default() -> Self {
        let mut s: Self = unsafe { std::mem::zeroed() };
        s.Header.BufferId = MFX_EXTBUFF_CODING_OPTION;
        s.Header.BufferSz = size_of::<Self>() as u32;
        s
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct mfxFrameData {
    pub ExtParam: *mut *mut mfxExtBuffer,
    pub NumExtParam: mfxU16,
    pub reserved: [mfxU16; 9],
    pub MemType: mfxU16,
    pub PitchHigh: mfxU16,
    pub TimeStamp: mfxU64,
    pub FrameOrder: mfxU32,
    pub Locked: mfxU16,
    pub Pitch: mfxU16,
    pub Y: *mut mfxU8,
    pub UV: *mut mfxU8,
    pub V: *mut mfxU8,
    pub A: *mut mfxU8,
    pub MemId: mfxMemId,
    pub Corrupted: mfxU16,
    pub DataFlag: mfxU16,
}

impl Default for mfxFrameData {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct mfxFrameSurface1 {
    pub reserved: [mfxU32; 2],
    pub FrameInterface: *mut c_void,
    pub Info: mfxFrameInfo,
    pub Data: mfxFrameData,
}

impl Default for mfxFrameSurface1 {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct mfxBitstream {
    pub EncryptedData: *mut c_void,
    pub ExtParam: *mut *mut mfxExtBuffer,
    pub NumExtParam: mfxU16,
    pub reserved1: mfxU16,
    pub CodecId: mfxU32,
    pub DecodeTimeStamp: mfxI64,
    pub TimeStamp: mfxU64,
    pub Data: *mut mfxU8,
    pub DataOffset: mfxU32,
    pub DataLength: mfxU32,
    pub MaxLength: mfxU32,
    pub PicStruct: mfxU16,
    pub FrameType: mfxU16,
    pub DataFlag: mfxU16,
    pub reserved2: mfxU16,
}

impl Default for mfxBitstream {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct mfxEncodeCtrl {
    pub Header: mfxExtBuffer,
    pub reserved: [mfxU32; 4],
    pub reserved1: mfxU16,
    pub MfxNalUnitType: mfxU16,
    pub SkipFrame: mfxU16,
    pub QP: mfxU16,
    pub FrameType: mfxU16,
    pub NumExtParam: mfxU16,
    pub NumPayload: mfxU16,
    pub reserved2: mfxU16,
    pub ExtParam: *mut *mut mfxExtBuffer,
    pub Payload: *mut *mut c_void,
}

impl Default for mfxEncodeCtrl {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct mfxInitParam {
    pub Implementation: mfxIMPL,
    pub Version: mfxVersion,
    pub ExternalThreads: mfxU16,
    pub ExtParam: *mut *mut mfxExtBuffer,
    pub NumExtParam: mfxU16,
    pub GPUCopy: mfxU16,
    pub reserved: [mfxU16; 21],
}

impl Default for mfxInitParam {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union mfxVariantData {
    pub U8: mfxU8,
    pub I8: mfxI8,
    pub U16: mfxU16,
    pub I16: mfxI16,
    pub U32: mfxU32,
    pub I32: mfxI32,
    pub U64: mfxU64,
    pub I64: mfxI64,
    pub F32: mfxF32,
    pub F64: mfxF64,
    pub FP16: mfxU16,
    pub Ptr: mfxHDL,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct mfxVariant {
    pub Version: mfxStructVersion,
    pub Type: u32,
    pub Data: mfxVariantData,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct mfxHDLPair {
    pub first: mfxHDL,
    pub second: mfxHDL,
}

#[repr(C)]
pub struct mfxFrameAllocator {
    pub pthis: mfxHDL,
    pub Alloc: Option<
        unsafe extern "C" fn(pthis: mfxHDL, request: *mut c_void, response: *mut c_void) -> mfxStatus,
    >,
    pub Lock: Option<
        unsafe extern "C" fn(pthis: mfxHDL, mid: mfxMemId, ptr: *mut mfxFrameData) -> mfxStatus,
    >,
    pub Unlock: Option<
        unsafe extern "C" fn(pthis: mfxHDL, mid: mfxMemId, ptr: *mut mfxFrameData) -> mfxStatus,
    >,
    pub GetHDL: Option<
        unsafe extern "C" fn(pthis: mfxHDL, mid: mfxMemId, handle: *mut mfxHDL) -> mfxStatus,
    >,
    pub Free: Option<unsafe extern "C" fn(pthis: mfxHDL, response: *mut c_void) -> mfxStatus>,
    pub reserved: [mfxU32; 4],
}

// 编译期 C ABI 布局守卫
const _: () = {
    assert!(size_of::<mfxVersion>() == 4);
    assert!(size_of::<mfxExtBuffer>() == 8);
    assert!(size_of::<mfxFrameId>() == 8);
    assert!(size_of::<mfxFrameInfo>() == 68);
    assert!(size_of::<mfxInfoMFX>() == 136);
    assert!(size_of::<mfxInfoVPP>() == 168);
    assert!(size_of::<mfxVideoParam>() == 208);
    assert!(offset_of!(mfxVideoParam, AsyncDepth) == 14);
    assert!(offset_of!(mfxVideoParam, inner) == 16);
    assert!(offset_of!(mfxVideoParam, IOPattern) == 186);
    assert!(offset_of!(mfxVideoParam, ExtParam) == 192);
    assert!(size_of::<mfxExtCodingOption>() == 64);
    assert!(size_of::<mfxFrameData>() == 96);
    assert!(offset_of!(mfxFrameData, TimeStamp) == 32);
    assert!(offset_of!(mfxFrameData, MemId) == 80);
    assert!(size_of::<mfxFrameSurface1>() == 184);
    assert!(offset_of!(mfxFrameSurface1, Info) == 16);
    assert!(offset_of!(mfxFrameSurface1, Data) == 88);
    assert!(size_of::<mfxBitstream>() == 72);
    assert!(offset_of!(mfxBitstream, Data) == 40);
    assert!(offset_of!(mfxBitstream, DataLength) == 52);
    assert!(size_of::<mfxVariant>() == 16);
    assert!(size_of::<mfxEncodeCtrl>() == 56);
};

// ============================================================================
// 动态加载 libvpl.dll -> libmfx-gen.dll -> libmfxhw64.dll
// ============================================================================

type MFXLoadFn = unsafe extern "C" fn() -> mfxLoader;
type MFXUnloadFn = unsafe extern "C" fn(loader: mfxLoader);
type MFXCreateConfigFn = unsafe extern "C" fn(loader: mfxLoader) -> mfxConfig;
type MFXSetConfigFilterPropertyFn =
    unsafe extern "C" fn(config: mfxConfig, name: *const mfxU8, value: mfxVariant) -> mfxStatus;
type MFXCreateSessionFn =
    unsafe extern "C" fn(loader: mfxLoader, idx: mfxU32, session: *mut mfxSession) -> mfxStatus;
type MFXInitExFn = unsafe extern "C" fn(par: mfxInitParam, session: *mut mfxSession) -> mfxStatus;
type MFXCloseFn = unsafe extern "C" fn(session: mfxSession) -> mfxStatus;
type MFXVideoCORE_SetHandleFn =
    unsafe extern "C" fn(session: mfxSession, type_: u32, hdl: mfxHDL) -> mfxStatus;
type MFXVideoCORE_SetFrameAllocatorFn =
    unsafe extern "C" fn(session: mfxSession, allocator: *mut mfxFrameAllocator) -> mfxStatus;
type MFXVideoCORE_SyncOperationFn =
    unsafe extern "C" fn(session: mfxSession, syncp: mfxSyncPoint, wait: mfxU32) -> mfxStatus;
type MFXVideoENCODE_QueryFn = unsafe extern "C" fn(
    session: mfxSession,
    in_par: *mut mfxVideoParam,
    out_par: *mut mfxVideoParam,
) -> mfxStatus;
type MFXVideoENCODE_InitFn =
    unsafe extern "C" fn(session: mfxSession, par: *mut mfxVideoParam) -> mfxStatus;
type MFXVideoENCODE_ResetFn =
    unsafe extern "C" fn(session: mfxSession, par: *mut mfxVideoParam) -> mfxStatus;
type MFXVideoENCODE_CloseFn = unsafe extern "C" fn(session: mfxSession) -> mfxStatus;
type MFXVideoENCODE_EncodeFrameAsyncFn = unsafe extern "C" fn(
    session: mfxSession,
    ctrl: *mut mfxEncodeCtrl,
    surface: *mut mfxFrameSurface1,
    bs: *mut mfxBitstream,
    syncp: *mut mfxSyncPoint,
) -> mfxStatus;

struct OneVplLibrary {
    _module: HMODULE,
    dll_name: &'static str,
    mfx_load: Option<MFXLoadFn>,
    mfx_unload: Option<MFXUnloadFn>,
    mfx_create_config: Option<MFXCreateConfigFn>,
    mfx_set_filter: Option<MFXSetConfigFilterPropertyFn>,
    mfx_create_session: Option<MFXCreateSessionFn>,
    mfx_init_ex: Option<MFXInitExFn>,
    mfx_close: MFXCloseFn,
    set_handle: MFXVideoCORE_SetHandleFn,
    set_frame_allocator: Option<MFXVideoCORE_SetFrameAllocatorFn>,
    sync_op: MFXVideoCORE_SyncOperationFn,
    encode_query: Option<MFXVideoENCODE_QueryFn>,
    encode_init: MFXVideoENCODE_InitFn,
    encode_reset: MFXVideoENCODE_ResetFn,
    encode_close: MFXVideoENCODE_CloseFn,
    encode_frame_async: MFXVideoENCODE_EncodeFrameAsyncFn,
}

unsafe impl Send for OneVplLibrary {}
unsafe impl Sync for OneVplLibrary {}

static ONEVPL_LIB: OnceLock<std::result::Result<OneVplLibrary, String>> = OnceLock::new();

fn load_onevpl_library() -> Result<&'static OneVplLibrary> {
    let res = ONEVPL_LIB.get_or_init(|| unsafe {
        let mut last_err = String::new();
        for &dll in &ONEVPL_DLL_CANDIDATES {
            let wide: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
            let Ok(module) = LoadLibraryW(PCWSTR(wide.as_ptr())) else {
                last_err = format!("{dll} not present");
                continue;
            };

            let mfx_load: Option<MFXLoadFn> =
                GetProcAddress(module, s!("MFXLoad")).map(|p| std::mem::transmute(p));
            let mfx_unload: Option<MFXUnloadFn> =
                GetProcAddress(module, s!("MFXUnload")).map(|p| std::mem::transmute(p));
            let mfx_create_config: Option<MFXCreateConfigFn> =
                GetProcAddress(module, s!("MFXCreateConfig")).map(|p| std::mem::transmute(p));
            let mfx_set_filter: Option<MFXSetConfigFilterPropertyFn> =
                GetProcAddress(module, s!("MFXSetConfigFilterProperty"))
                    .map(|p| std::mem::transmute(p));
            let mfx_create_session: Option<MFXCreateSessionFn> =
                GetProcAddress(module, s!("MFXCreateSession")).map(|p| std::mem::transmute(p));
            let mfx_init_ex: Option<MFXInitExFn> =
                GetProcAddress(module, s!("MFXInitEx")).map(|p| std::mem::transmute(p));

            let has_vpl2 = mfx_load.is_some()
                && mfx_unload.is_some()
                && mfx_create_config.is_some()
                && mfx_set_filter.is_some()
                && mfx_create_session.is_some();
            if !has_vpl2 && mfx_init_ex.is_none() {
                last_err = format!("{dll} missing MFXLoad/MFXInitEx entrypoints");
                continue;
            }

            let Some(mfx_close_raw) = GetProcAddress(module, s!("MFXClose")) else {
                last_err = format!("{dll} missing MFXClose");
                continue;
            };
            let Some(set_handle_raw) = GetProcAddress(module, s!("MFXVideoCORE_SetHandle")) else {
                last_err = format!("{dll} missing MFXVideoCORE_SetHandle");
                continue;
            };
            let Some(sync_op_raw) = GetProcAddress(module, s!("MFXVideoCORE_SyncOperation")) else {
                last_err = format!("{dll} missing MFXVideoCORE_SyncOperation");
                continue;
            };
            let Some(encode_init_raw) = GetProcAddress(module, s!("MFXVideoENCODE_Init")) else {
                last_err = format!("{dll} missing MFXVideoENCODE_Init");
                continue;
            };
            let Some(encode_reset_raw) = GetProcAddress(module, s!("MFXVideoENCODE_Reset")) else {
                last_err = format!("{dll} missing MFXVideoENCODE_Reset");
                continue;
            };
            let Some(encode_close_raw) = GetProcAddress(module, s!("MFXVideoENCODE_Close")) else {
                last_err = format!("{dll} missing MFXVideoENCODE_Close");
                continue;
            };
            let Some(encode_frame_raw) =
                GetProcAddress(module, s!("MFXVideoENCODE_EncodeFrameAsync"))
            else {
                last_err = format!("{dll} missing MFXVideoENCODE_EncodeFrameAsync");
                continue;
            };

            return Ok(OneVplLibrary {
                _module: module,
                dll_name: dll,
                mfx_load,
                mfx_unload,
                mfx_create_config,
                mfx_set_filter,
                mfx_create_session,
                mfx_init_ex,
                mfx_close: std::mem::transmute(mfx_close_raw),
                set_handle: std::mem::transmute(set_handle_raw),
                set_frame_allocator: GetProcAddress(module, s!("MFXVideoCORE_SetFrameAllocator"))
                    .map(|p| std::mem::transmute(p)),
                sync_op: std::mem::transmute(sync_op_raw),
                encode_query: GetProcAddress(module, s!("MFXVideoENCODE_Query"))
                    .map(|p| std::mem::transmute(p)),
                encode_init: std::mem::transmute(encode_init_raw),
                encode_reset: std::mem::transmute(encode_reset_raw),
                encode_close: std::mem::transmute(encode_close_raw),
                encode_frame_async: std::mem::transmute(encode_frame_raw),
            });
        }
        Err(format!(
            "none of [libvpl.dll, libmfx-gen.dll, libmfxhw64.dll] available ({last_err})"
        ))
    });

    match res {
        Ok(lib) => Ok(lib),
        Err(msg) => Err(anyhow!("{msg}")),
    }
}

/// 动态探测本机可用的 Intel oneVPL / MediaSDK DLL 名称。
pub fn probe_onevpl_dll() -> Option<&'static str> {
    load_onevpl_library().ok().map(|l| l.dll_name)
}

/// 查询 `ID3D11Device` 对应 DXGI 适配器 `(VendorId, AdapterLuid)`。
pub fn query_d3d11_vendor_luid(device: &ID3D11Device) -> Option<(u32, LUID)> {
    unsafe {
        let dxgi_dev = device.cast::<IDXGIDevice>().ok()?;
        let adapter = dxgi_dev.GetAdapter().ok()?;
        let desc = adapter.GetDesc().ok()?;
        Some((desc.VendorId, desc.AdapterLuid))
    }
}

/// 判断 `ID3D11Device` 是否属于 Intel 适配器（`VendorId == 0x8086`）。
pub fn is_intel_d3d11_device(device: &ID3D11Device) -> bool {
    query_d3d11_vendor_luid(device).is_some_and(|(vid, _)| vid == INTEL_VENDOR_ID)
}

/// 在本机首张非软件 Intel DXGI 适配器上创建启用多线程保护与视频支持的 `ID3D11Device`。
pub fn create_intel_d3d11_device() -> Option<ID3D11Device> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        for idx in 0..8u32 {
            let Ok(adapter) = factory.EnumAdapters1(idx) else {
                break;
            };
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                continue;
            }
            if desc.VendorId != INTEL_VENDOR_ID {
                continue;
            }
            let levels = [D3D_FEATURE_LEVEL_11_0];
            let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            let mut dev = None;
            if D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                None,
                flags,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                None,
            )
            .is_ok()
            {
                if let Some(d) = dev {
                    if let Ok(mt) = d.cast::<ID3D11Multithread>() {
                        let _ = mt.SetMultithreadProtected(true);
                    }
                    return Some(d);
                }
            }
        }
        None
    }
}

// ============================================================================
// 外部 D3D11 纹理 MemId 分配器回调（支撑 MFX_IOPATTERN_IN_VIDEO_MEMORY）
// ============================================================================

unsafe extern "C" fn vpl_alloc_stub(
    _pthis: mfxHDL,
    _request: *mut c_void,
    _response: *mut c_void,
) -> mfxStatus {
    MFX_ERR_UNSUPPORTED
}

unsafe extern "C" fn vpl_lock_stub(
    _pthis: mfxHDL,
    _mid: mfxMemId,
    _ptr: *mut mfxFrameData,
) -> mfxStatus {
    MFX_ERR_UNSUPPORTED
}

unsafe extern "C" fn vpl_unlock_stub(
    _pthis: mfxHDL,
    _mid: mfxMemId,
    _ptr: *mut mfxFrameData,
) -> mfxStatus {
    MFX_ERR_UNSUPPORTED
}

unsafe extern "C" fn vpl_get_hdl(
    _pthis: mfxHDL,
    mid: mfxMemId,
    handle: *mut mfxHDL,
) -> mfxStatus {
    if mid.is_null() || handle.is_null() {
        return MFX_ERR_UNKNOWN;
    }
    *handle = mid;
    MFX_ERR_NONE
}

unsafe extern "C" fn vpl_free_stub(_pthis: mfxHDL, _response: *mut c_void) -> mfxStatus {
    MFX_ERR_NONE
}

// ============================================================================
// OneVplEncoder 实现与 GAP-02 惰性回落闭环
// ============================================================================

#[derive(Clone, Copy, Debug)]
pub struct OneVplEncoderOptions {
    pub codec: VideoCodecKind,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub full_range_bt709: bool,
    pub allow_sw_fallback: bool,
}

struct OneVplSession {
    lib: &'static OneVplLibrary,
    loader: mfxLoader,
    session: mfxSession,
    encode_initialized: bool,
    video_param: mfxVideoParam,
    ext_coding_opt: Box<mfxExtCodingOption>,
    ext_ptrs: Box<[*mut mfxExtBuffer; 1]>,
    allocator: Box<mfxFrameAllocator>,
    bitstream_buf: Vec<u8>,
    codec: VideoCodecKind,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    frame_pts_index: u64,
    force_next_idr: bool,
    cached_vps: Option<Vec<u8>>,
    cached_sps: Option<Vec<u8>>,
    cached_pps: Option<Vec<u8>>,
}

unsafe impl Send for OneVplSession {}

impl OneVplSession {
    /// 重新绑定 `ext_ptrs[0]` 与 `video_param.ExtParam` 至当前堆地址，防止结构体移动或参数重置后悬垂。
    fn refresh_ext_ptrs(&mut self) {
        if matches!(self.codec, VideoCodecKind::H264 | VideoCodecKind::Hevc) {
            self.ext_ptrs[0] = (&mut *self.ext_coding_opt as *mut mfxExtCodingOption).cast();
            self.video_param.ExtParam = self.ext_ptrs.as_mut_ptr();
            self.video_param.NumExtParam = 1;
        } else {
            self.ext_ptrs[0] = null_mut();
            self.video_param.ExtParam = null_mut();
            self.video_param.NumExtParam = 0;
        }
    }
}

impl Drop for OneVplSession {
    fn drop(&mut self) {
        unsafe {
            if self.encode_initialized && !self.session.is_null() {
                let _ = (self.lib.encode_close)(self.session);
                self.encode_initialized = false;
            }
            if !self.session.is_null() {
                let _ = (self.lib.mfx_close)(self.session);
                self.session = null_mut();
            }
            if !self.loader.is_null() {
                if let Some(unload) = self.lib.mfx_unload {
                    unload(self.loader);
                }
                self.loader = null_mut();
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct TestFaultInjection {
    force_error: bool,
    artificial_delay: Duration,
}

pub struct OneVplEncoder {
    device: ID3D11Device,
    d3d_context: ID3D11DeviceContext,
    adapter_luid: LUID,
    opts: OneVplEncoderOptions,
    vpl_name: String,
    active_name: String,
    active_hw: bool,
    active_zero_copy: bool,
    fallen_back: bool,
    first_frame_completed: bool,
    first_frame_timeout: Duration,
    test_fault: TestFaultInjection,
    session: Mutex<Option<OneVplSession>>,
    fallback: Mutex<Option<MfDualSlotEncoder>>,
    staging_nv12_default: Option<ID3D11Texture2D>,
    readback_nv12_staging: Option<(ID3D11Texture2D, u32, u32)>,
}

unsafe impl Send for OneVplEncoder {}

impl OneVplEncoder {
    /// 基于调用方 `ID3D11Device` 创建原生 Intel oneVPL 零拷贝编码器。
    ///
    /// 严格校验 `VendorId == 0x8086`（Intel）；若 `libvpl.dll` / `libmfx-gen.dll` / `libmfxhw64.dll`
    /// 均不存在，立即返回明确错误以便上层 0ms 回落至 `MfDualSlotEncoder`。
    pub fn new_on_d3d11(device: &ID3D11Device, mut opts: OneVplEncoderOptions) -> Result<Self> {
        let (vendor_id, adapter_luid) = query_d3d11_vendor_luid(device)
            .ok_or_else(|| anyhow!("failed to query DXGI adapter VendorId for D3D11 device"))?;
        ensure!(
            vendor_id == INTEL_VENDOR_ID,
            "D3D11 device VendorId 0x{vendor_id:04X} is not Intel (0x8086)"
        );

        opts.width = (opts.width.max(64)) & !1;
        opts.height = (opts.height.max(64)) & !1;
        opts.fps = opts.fps.clamp(5, 144);
        opts.bitrate_kbps = opts.bitrate_kbps.clamp(400, 65_000);

        let lib = load_onevpl_library()?;
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        let d3d_context = unsafe { device.GetImmediateContext()? };

        let codec_id = match opts.codec {
            VideoCodecKind::H264 => MFX_CODEC_AVC,
            VideoCodecKind::Hevc => MFX_CODEC_HEVC,
            VideoCodecKind::Av1 => MFX_CODEC_AV1,
        };

        let mut loader: mfxLoader = null_mut();
        let mut session: mfxSession = null_mut();
        unsafe {
            if let (Some(mfx_load), Some(mfx_create_cfg), Some(mfx_set_flt), Some(mfx_create_sess)) = (
                lib.mfx_load,
                lib.mfx_create_config,
                lib.mfx_set_filter,
                lib.mfx_create_session,
            ) {
                loader = mfx_load();
                if loader.is_null() {
                    bail!("oneVPL MFXLoad returned NULL");
                }
                let cfg = mfx_create_cfg(loader);
                if !cfg.is_null() {
                    let impl_var = mfxVariant {
                        Version: mfxStructVersion { Minor: 0, Major: 1 },
                        Type: MFX_VARIANT_TYPE_U32,
                        Data: mfxVariantData {
                            U32: MFX_IMPL_TYPE_HARDWARE,
                        },
                    };
                    let _ = mfx_set_flt(
                        cfg,
                        b"mfxImplDescription.Impl\0".as_ptr(),
                        impl_var,
                    );
                    let codec_var = mfxVariant {
                        Version: mfxStructVersion { Minor: 0, Major: 1 },
                        Type: MFX_VARIANT_TYPE_U32,
                        Data: mfxVariantData { U32: codec_id },
                    };
                    let _ = mfx_set_flt(
                        cfg,
                        b"mfxImplDescription.mfxEncoderDescription.encoder.CodecID\0".as_ptr(),
                        codec_var,
                    );
                }
                let st = mfx_create_sess(loader, 0, &mut session);
                if st < MFX_ERR_NONE || session.is_null() {
                    if let Some(unload) = lib.mfx_unload {
                        unload(loader);
                    }
                    bail!("oneVPL MFXCreateSession failed: mfxStatus={st}");
                }
            } else if let Some(init_ex) = lib.mfx_init_ex {
                let par = mfxInitParam {
                    Implementation: MFX_IMPL_HARDWARE_ANY | MFX_IMPL_VIA_D3D11,
                    Version: mfxVersion { Major: 1, Minor: 35 },
                    ..Default::default()
                };
                let st = init_ex(par, &mut session);
                if st < MFX_ERR_NONE || session.is_null() {
                    bail!("oneVPL MFXInitEx failed: mfxStatus={st}");
                }
            } else {
                bail!("oneVPL session creation entrypoints unavailable");
            }
        }

        let mut sess = OneVplSession {
            lib,
            loader,
            session,
            encode_initialized: false,
            video_param: mfxVideoParam::default(),
            ext_coding_opt: Box::new(mfxExtCodingOption::default()),
            ext_ptrs: Box::new([null_mut()]),
            allocator: Box::new(mfxFrameAllocator {
                pthis: null_mut(),
                Alloc: Some(vpl_alloc_stub),
                Lock: Some(vpl_lock_stub),
                Unlock: Some(vpl_unlock_stub),
                GetHDL: Some(vpl_get_hdl),
                Free: Some(vpl_free_stub),
                reserved: [0; 4],
            }),
            bitstream_buf: vec![0u8; 4 * 1024 * 1024],
            codec: opts.codec,
            width: opts.width,
            height: opts.height,
            fps: opts.fps,
            bitrate_kbps: opts.bitrate_kbps,
            frame_pts_index: 0,
            force_next_idr: true,
            cached_vps: None,
            cached_sps: None,
            cached_pps: None,
        };

        unsafe {
            let h_st = (lib.set_handle)(
                sess.session,
                MFX_HANDLE_D3D11_DEVICE,
                device.as_raw(),
            );
            if h_st < MFX_ERR_NONE {
                bail!("MFXVideoCORE_SetHandle(D3D11_DEVICE) failed: mfxStatus={h_st}");
            }
            if let Some(set_alloc) = lib.set_frame_allocator {
                let a_st = set_alloc(sess.session, &mut *sess.allocator);
                if a_st < MFX_ERR_NONE {
                    bail!("MFXVideoCORE_SetFrameAllocator failed: mfxStatus={a_st}");
                }
            }
        }

        Self::build_video_param(&mut sess, opts.width, opts.height, opts.fps, opts.bitrate_kbps);
        unsafe {
            if let Some(query_fn) = lib.encode_query {
                sess.refresh_ext_ptrs();
                let _ = query_fn(sess.session, &mut sess.video_param, &mut sess.video_param);
            }
            sess.refresh_ext_ptrs();
            let init_st = (lib.encode_init)(sess.session, &mut sess.video_param);
            if init_st < MFX_ERR_NONE {
                bail!(
                    "MFXVideoENCODE_Init({}, {}x{}) failed: mfxStatus={init_st}",
                    opts.codec.label(),
                    opts.width,
                    opts.height
                );
            }
            sess.encode_initialized = true;
        }

        let vpl_name = format!(
            "Intel oneVPL Native ({}, {}, LUID {:x}:{:x})",
            lib.dll_name,
            opts.codec.label(),
            adapter_luid.HighPart,
            adapter_luid.LowPart
        );
        tracing::info!(
            encoder = %vpl_name,
            codec = opts.codec.label(),
            width = opts.width,
            height = opts.height,
            fps = opts.fps,
            bitrate_kbps = opts.bitrate_kbps,
            "Intel oneVPL Native DX11 zero-copy encoder ready"
        );

        Ok(Self {
            device: device.clone(),
            d3d_context,
            adapter_luid,
            opts,
            active_name: vpl_name.clone(),
            vpl_name,
            active_hw: true,
            active_zero_copy: true,
            fallen_back: false,
            first_frame_completed: false,
            first_frame_timeout: Duration::from_millis(ONEVPL_FIRST_FRAME_TIMEOUT_MS),
            test_fault: TestFaultInjection::default(),
            session: Mutex::new(Some(sess)),
            fallback: Mutex::new(None),
            staging_nv12_default: None,
            readback_nv12_staging: None,
        })
    }

    fn build_video_param(
        sess: &mut OneVplSession,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) {
        let aligned_w = ((width + 15) & !15) as u16;
        let aligned_h = ((height + 15) & !15) as u16;
        let target_kbps = bitrate_kbps.clamp(400, 65_000) as u16;
        let max_kbps = ((u32::from(target_kbps) * 5) / 4).min(65_000) as u16;
        let codec_id = match sess.codec {
            VideoCodecKind::H264 => MFX_CODEC_AVC,
            VideoCodecKind::Hevc => MFX_CODEC_HEVC,
            VideoCodecKind::Av1 => MFX_CODEC_AV1,
        };

        sess.video_param = mfxVideoParam::default();
        sess.video_param.AsyncDepth = 1;
        sess.video_param.IOPattern = MFX_IOPATTERN_IN_VIDEO_MEMORY;

        unsafe {
            let mfx = &mut sess.video_param.inner.mfx;
            mfx.LowPower = MFX_CODINGOPTION_ON;
            mfx.CodecId = codec_id;
            mfx.TargetUsage = MFX_TARGETUSAGE_BEST_SPEED;
            mfx.GopPicSize = (fps.clamp(5, 144) * 4) as u16;
            mfx.GopRefDist = 1; // 零 B 帧低延迟
            mfx.IdrInterval = 1;
            mfx.RateControlMethod = MFX_RATECONTROL_CBR;
            mfx.TargetKbps = target_kbps;
            mfx.MaxKbps = max_kbps;
            mfx.NumRefFrame = 1;
            mfx.FrameInfo.FourCC = MFX_FOURCC_NV12;
            mfx.FrameInfo.ChromaFormat = MFX_CHROMAFORMAT_YUV420;
            mfx.FrameInfo.PicStruct = MFX_PICSTRUCT_PROGRESSIVE;
            mfx.FrameInfo.Width = aligned_w;
            mfx.FrameInfo.Height = aligned_h;
            mfx.FrameInfo.CropX = 0;
            mfx.FrameInfo.CropY = 0;
            mfx.FrameInfo.CropW = width as u16;
            mfx.FrameInfo.CropH = height as u16;
            mfx.FrameInfo.FrameRateExtN = fps.clamp(5, 144);
            mfx.FrameInfo.FrameRateExtD = 1;
            mfx.FrameInfo.BitDepthLuma = 8;
            mfx.FrameInfo.BitDepthChroma = 8;
        }

        if matches!(sess.codec, VideoCodecKind::H264 | VideoCodecKind::Hevc) {
            sess.ext_coding_opt.MaxDecFrameBuffering = 1;
            sess.ext_coding_opt.AUDelimiter = MFX_CODINGOPTION_OFF;
            sess.ext_coding_opt.PicTimingSEI = MFX_CODINGOPTION_OFF;
            sess.ext_coding_opt.NalHrdConformance = MFX_CODINGOPTION_OFF;
        }
        sess.refresh_ext_ptrs();
    }

    pub fn fps(&self) -> u32 {
        self.opts.fps
    }

    pub fn is_fallen_back(&self) -> bool {
        self.fallen_back
    }

    pub fn set_first_frame_timeout_for_test(&mut self, timeout: Duration) {
        self.first_frame_timeout = timeout;
    }

    pub fn inject_fault_for_test(&mut self, force_error: bool, artificial_delay: Duration) {
        self.test_fault = TestFaultInjection {
            force_error,
            artificial_delay,
        };
    }

    fn reset_bitrate_native(sess: &mut OneVplSession, bitrate_kbps: u32, fps: Option<u32>) -> bool {
        let clamped_br = bitrate_kbps.clamp(400, 65_000);
        let max_kbps = ((clamped_br * 5) / 4).min(65_000) as u16;
        unsafe {
            sess.video_param.inner.mfx.TargetKbps = clamped_br as u16;
            sess.video_param.inner.mfx.MaxKbps = max_kbps;
            if let Some(new_fps) = fps {
                let f = new_fps.clamp(5, 144);
                sess.video_param.inner.mfx.FrameInfo.FrameRateExtN = f;
                sess.video_param.inner.mfx.FrameInfo.FrameRateExtD = 1;
                sess.fps = f;
            }
            sess.refresh_ext_ptrs();
            let st = (sess.lib.encode_reset)(sess.session, &mut sess.video_param);
            if st >= MFX_ERR_NONE {
                sess.bitrate_kbps = clamped_br;
                true
            } else {
                false
            }
        }
    }

    fn encode_d3d11_native(
        device: &ID3D11Device,
        sess: &mut OneVplSession,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
        budget: Duration,
        fault: TestFaultInjection,
        is_first_frame: bool,
    ) -> Result<Vec<EncodedPacket>> {
        let started = Instant::now();
        if fault.force_error {
            bail!("injected Intel oneVPL driver error");
        }
        if !fault.artificial_delay.is_zero() {
            std::thread::sleep(fault.artificial_delay);
            if is_first_frame && started.elapsed() > budget {
                bail!(
                    "Intel oneVPL first-frame encoding exceeded {} ms budget",
                    budget.as_millis()
                );
            }
        }

        let mut hdl_pair = mfxHDLPair {
            first: nv12_tex.as_raw(),
            second: null_mut(),
        };
        let mut surface = mfxFrameSurface1::default();
        unsafe {
            surface.Info = sess.video_param.inner.mfx.FrameInfo;
        }
        surface.Data.MemId = (&mut hdl_pair as *mut mfxHDLPair).cast::<c_void>();
        surface.Data.TimeStamp = sess.frame_pts_index * (90_000 / u64::from(sess.fps.max(1)));
        sess.frame_pts_index += 1;

        let need_idr = force_idr || sess.force_next_idr;
        sess.force_next_idr = false;
        let mut ctrl = mfxEncodeCtrl::default();
        let ctrl_ptr = if need_idr {
            ctrl.FrameType = MFX_FRAMETYPE_I | MFX_FRAMETYPE_REF | MFX_FRAMETYPE_IDR;
            &mut ctrl as *mut mfxEncodeCtrl
        } else {
            null_mut()
        };

        let mut bs = mfxBitstream {
            Data: sess.bitstream_buf.as_mut_ptr(),
            MaxLength: sess.bitstream_buf.len() as u32,
            ..Default::default()
        };
        let mut syncp: mfxSyncPoint = null_mut();

        let mut device_failed_retries = 0u32;
        loop {
            let st = unsafe {
                (sess.lib.encode_frame_async)(
                    sess.session,
                    ctrl_ptr,
                    &mut surface,
                    &mut bs,
                    &mut syncp,
                )
            };
            if st == MFX_ERR_DEVICE_FAILED {
                if let Some(reason) = crate::device_removed_reason(device) {
                    if crate::is_dxgi_device_lost_hr(reason) {
                        return Err(anyhow!(crate::GpuDeviceLostError {
                            stage: "onevpl_encode_frame_async",
                            hr: reason,
                            removed_reason: Some(reason),
                        }));
                    }
                }
                device_failed_retries += 1;
                if device_failed_retries > 2 || started.elapsed() > budget {
                    bail!("oneVPL EncodeFrameAsync reported MFX_ERR_DEVICE_FAILED ({st})");
                }
                std::thread::yield_now();
                continue;
            }
            if st == MFX_WRN_IN_EXECUTION {
                if started.elapsed() > budget {
                    bail!("oneVPL EncodeFrameAsync exceeded timeout budget (mfxStatus={st})");
                }
                std::thread::yield_now();
                continue;
            }
            if st == MFX_ERR_MORE_DATA {
                if is_first_frame {
                    bail!("oneVPL EncodeFrameAsync requested MFX_ERR_MORE_DATA on first frame");
                }
                return Ok(Vec::new());
            }
            if st < MFX_ERR_NONE {
                if let Some(reason) = crate::device_removed_reason(device) {
                    if crate::is_dxgi_device_lost_hr(reason) {
                        return Err(anyhow!(crate::GpuDeviceLostError {
                            stage: "onevpl_encode_frame_async",
                            hr: reason,
                            removed_reason: Some(reason),
                        }));
                    }
                }
                bail!("MFXVideoENCODE_EncodeFrameAsync failed: mfxStatus={st}");
            }
            break;
        }

        if syncp.is_null() {
            if is_first_frame {
                bail!("oneVPL EncodeFrameAsync returned NULL mfxSyncPoint");
            }
            return Ok(Vec::new());
        }

        let wait_ms = if is_first_frame {
            budget.as_millis().max(1) as u32
        } else {
            ONEVPL_STEADY_SYNC_TIMEOUT_MS
        };
        let sync_st = unsafe { (sess.lib.sync_op)(sess.session, syncp, wait_ms) };
        if sync_st != MFX_ERR_NONE {
            if let Some(reason) = crate::device_removed_reason(device) {
                if crate::is_dxgi_device_lost_hr(reason) {
                    return Err(anyhow!(crate::GpuDeviceLostError {
                        stage: "onevpl_sync_operation",
                        hr: reason,
                        removed_reason: Some(reason),
                    }));
                }
            }
            bail!("MFXVideoCORE_SyncOperation failed: mfxStatus={sync_st}");
        }
        if is_first_frame && started.elapsed() > budget {
            bail!("Intel oneVPL first frame exceeded {} ms budget", budget.as_millis());
        }

        let off = bs.DataOffset as usize;
        let len = bs.DataLength as usize;
        if len == 0 || off.saturating_add(len) > sess.bitstream_buf.len() {
            if is_first_frame {
                bail!("Intel oneVPL produced empty bitstream on first frame");
            }
            return Ok(Vec::new());
        }
        let bytes = sess.bitstream_buf[off..off + len].to_vec();
        let raw_kf = (bs.FrameType & MFX_FRAMETYPE_IDR) != 0 || sess.codec.is_keyframe(&bytes);
        let (data, keyframe) = match sess.codec {
            VideoCodecKind::H264 => ensure_idr_has_sps_pps(
                bytes,
                raw_kf,
                &mut sess.cached_sps,
                &mut sess.cached_pps,
            ),
            VideoCodecKind::Hevc => ensure_hevc_idr_has_param_sets(
                bytes,
                raw_kf,
                &mut sess.cached_vps,
                &mut sess.cached_sps,
                &mut sess.cached_pps,
            ),
            VideoCodecKind::Av1 => (bytes, raw_kf),
        };
        Ok(vec![EncodedPacket {
            data,
            keyframe,
            encode_timestamp: 0,
        }])
    }

    fn ensure_staging_nv12_texture(&mut self) -> Result<ID3D11Texture2D> {
        if let Some(tex) = &self.staging_nv12_default {
            return Ok(tex.clone());
        }
        let td = D3D11_TEXTURE2D_DESC {
            Width: self.opts.width,
            Height: self.opts.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex = None;
        unsafe { self.device.CreateTexture2D(&td, None, Some(&mut tex))? };
        let tex = tex.ok_or_else(|| anyhow!("CreateTexture2D(NV12) returned None"))?;
        self.staging_nv12_default = Some(tex.clone());
        Ok(tex)
    }

    fn readback_nv12_from_d3d11(&mut self, nv12_tex: &ID3D11Texture2D) -> Result<Vec<u8>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { nv12_tex.GetDesc(&mut desc) };
        let w = desc.Width;
        let h = desc.Height;
        let need_new = self
            .readback_nv12_staging
            .as_ref()
            .is_none_or(|(_, cw, ch)| *cw != w || *ch != h);
        if need_new {
            let mut st_desc = desc;
            st_desc.Usage = D3D11_USAGE_STAGING;
            st_desc.BindFlags = 0;
            st_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            st_desc.MiscFlags = 0;
            let mut st_tex = None;
            unsafe { self.device.CreateTexture2D(&st_desc, None, Some(&mut st_tex))? };
            let st_tex = st_tex.ok_or_else(|| anyhow!("CreateTexture2D(staging NV12) None"))?;
            self.readback_nv12_staging = Some((st_tex, w, h));
        }
        let st_tex = self.readback_nv12_staging.as_ref().unwrap().0.clone();
        unsafe {
            self.d3d_context.CopyResource(&st_tex, nv12_tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.d3d_context
                .Map(&st_tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            let src = mapped.pData as *const u8;
            let w_us = w as usize;
            let h_us = h as usize;
            let mut out = vec![0u8; w_us * h_us * 3 / 2];
            for row in 0..h_us {
                std::ptr::copy_nonoverlapping(
                    src.add(row * pitch),
                    out.as_mut_ptr().add(row * w_us),
                    w_us,
                );
            }
            let uv_base = h_us * pitch;
            let out_uv = h_us * w_us;
            for row in 0..(h_us / 2) {
                std::ptr::copy_nonoverlapping(
                    src.add(uv_base + row * pitch),
                    out.as_mut_ptr().add(out_uv + row * w_us),
                    w_us,
                );
            }
            self.d3d_context.Unmap(&st_tex, 0);
            Ok(out)
        }
    }

    fn activate_lazy_fallback(&mut self, reason: &str) -> Result<()> {
        if self.fallen_back {
            return Ok(());
        }
        tracing::warn!(
            encoder = %self.vpl_name,
            reason,
            "Intel oneVPL triggering 0-drop-frame lazy fallback to MfDualSlotEncoder"
        );
        if let Ok(mut guard) = self.session.lock() {
            *guard = None;
        }
        self.test_fault = TestFaultInjection::default();

        let (mf_dual, _) = open_mf_dual_slot_fallback(
            self.opts.codec,
            self.opts.width,
            self.opts.height,
            self.opts.fps,
            self.opts.bitrate_kbps,
            true,
            Some(&self.device),
            self.opts.allow_sw_fallback,
        )?;
        self.active_name = mf_dual.name().to_string();
        self.active_hw = mf_dual.is_hardware();
        self.active_zero_copy = mf_dual.is_zero_copy();
        self.fallen_back = true;
        if let Ok(mut fb_guard) = self.fallback.lock() {
            *fb_guard = Some(mf_dual);
        }
        Ok(())
    }

    fn encode_d3d11_with_fallback(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        if !self.active_zero_copy {
            let nv12 = self.readback_nv12_from_d3d11(nv12_tex)?;
            let mut fb = self
                .fallback
                .lock()
                .map_err(|_| anyhow!("oneVPL fallback mutex poisoned"))?;
            let enc = fb
                .as_mut()
                .ok_or_else(|| anyhow!("oneVPL fallback encoder missing"))?;
            return enc.encode_nv12_buffer(&nv12, force_idr);
        }
        let mut fb = self
            .fallback
            .lock()
            .map_err(|_| anyhow!("oneVPL fallback mutex poisoned"))?;
        let enc = fb
            .as_mut()
            .ok_or_else(|| anyhow!("oneVPL fallback encoder missing"))?;
        enc.encode_d3d11_texture(nv12_tex, force_idr)
    }
}

impl VideoEncoder for OneVplEncoder {
    fn codec(&self) -> VideoCodecKind {
        self.opts.codec
    }

    fn name(&self) -> &str {
        &self.active_name
    }

    fn is_hardware(&self) -> bool {
        self.active_hw
    }

    fn is_zero_copy(&self) -> bool {
        self.active_zero_copy
    }

    fn disable_zero_copy(&mut self) {
        self.active_zero_copy = false;
        if self.fallen_back {
            if let Ok(mut fb) = self.fallback.lock() {
                if let Some(enc) = fb.as_mut() {
                    enc.disable_zero_copy();
                }
            }
        }
    }

    fn encoder_d3d11_device(&self) -> Option<ID3D11Device> {
        Some(self.device.clone())
    }

    fn supports_instant_bitrate_reconfigure(&self) -> bool {
        !self.fallen_back
    }

    fn set_bitrate_kbps(&self, bitrate_kbps: u32) -> bool {
        if self.fallen_back {
            if let Ok(fb) = self.fallback.lock() {
                if let Some(enc) = fb.as_ref() {
                    return enc.set_bitrate_kbps(bitrate_kbps);
                }
            }
            return false;
        }
        if let Ok(mut guard) = self.session.lock() {
            if let Some(sess) = guard.as_mut() {
                return Self::reset_bitrate_native(sess, bitrate_kbps, None);
            }
        }
        false
    }

    fn set_rate_and_qp(
        &self,
        bitrate_kbps: u32,
        _min_qp: u32,
        _max_qp: u32,
        fps: u32,
        _tight_vbv: bool,
    ) -> bool {
        if self.fallen_back {
            if let Ok(fb) = self.fallback.lock() {
                if let Some(enc) = fb.as_ref() {
                    return enc.set_rate_and_qp(bitrate_kbps, _min_qp, _max_qp, fps, _tight_vbv);
                }
            }
            return false;
        }
        if let Ok(mut guard) = self.session.lock() {
            if let Some(sess) = guard.as_mut() {
                return Self::reset_bitrate_native(sess, bitrate_kbps, Some(fps));
            }
        }
        false
    }

    fn reconfigure_resolution(
        &mut self,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        min_qp: u32,
        max_qp: u32,
    ) -> bool {
        if self.fallen_back {
            if let Ok(mut fb) = self.fallback.lock() {
                if let Some(enc) = fb.as_mut() {
                    return enc.reconfigure_resolution(width, height, bitrate_kbps, min_qp, max_qp);
                }
            }
            return false;
        }
        let w = (width.max(64)) & !1;
        let h = (height.max(64)) & !1;
        let mut ok = false;
        if let Ok(mut guard) = self.session.lock() {
            if let Some(sess) = guard.as_mut() {
                let fps = sess.fps;
                Self::build_video_param(sess, w, h, fps, bitrate_kbps);
                unsafe {
                    sess.refresh_ext_ptrs();
                    let st = (sess.lib.encode_reset)(sess.session, &mut sess.video_param);
                    if st >= MFX_ERR_NONE {
                        ok = true;
                    } else {
                        let _ = (sess.lib.encode_close)(sess.session);
                        sess.encode_initialized = false;
                        sess.refresh_ext_ptrs();
                        if (sess.lib.encode_init)(sess.session, &mut sess.video_param) >= MFX_ERR_NONE
                        {
                            sess.encode_initialized = true;
                            ok = true;
                        }
                    }
                }
                if ok {
                    sess.width = w;
                    sess.height = h;
                    sess.bitrate_kbps = bitrate_kbps.clamp(400, 65_000);
                    sess.force_next_idr = true;
                    sess.cached_vps = None;
                    sess.cached_sps = None;
                    sess.cached_pps = None;
                }
            }
        }
        if ok {
            self.opts.width = w;
            self.opts.height = h;
            self.opts.bitrate_kbps = bitrate_kbps.clamp(400, 65_000);
            self.staging_nv12_default = None;
            true
        } else {
            false
        }
    }

    fn encode_d3d11_texture(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        if self.fallen_back {
            return self.encode_d3d11_with_fallback(nv12_tex, force_idr);
        }

        let is_first = !self.first_frame_completed;
        let budget = if is_first {
            self.first_frame_timeout
        } else {
            Duration::from_millis(u64::from(ONEVPL_STEADY_SYNC_TIMEOUT_MS))
        };
        let fault = self.test_fault;

        let native_res = {
            let mut guard = self
                .session
                .lock()
                .map_err(|_| anyhow!("oneVPL session mutex poisoned"))?;
            match guard.as_mut() {
                Some(sess) => {
                    Self::encode_d3d11_native(&self.device, sess, nv12_tex, force_idr, budget, fault, is_first)
                }
                None => Err(anyhow!("oneVPL session unavailable")),
            }
        };

        match native_res {
            Ok(pkts) => {
                self.first_frame_completed = true;
                self.test_fault = TestFaultInjection::default();
                Ok(pkts)
            }
            Err(err) => {
                if err.downcast_ref::<crate::GpuDeviceLostError>().is_some() {
                    return Err(err);
                }
                if let Some(reason) = crate::device_removed_reason(&self.device) {
                    if crate::is_dxgi_device_lost_hr(reason) {
                        return Err(anyhow!(crate::GpuDeviceLostError {
                            stage: "onevpl_encode_d3d11_texture",
                            hr: reason,
                            removed_reason: Some(reason),
                        }));
                    }
                }
                self.activate_lazy_fallback(&err.to_string())?;
                self.encode_d3d11_with_fallback(nv12_tex, true)
            }
        }
    }

    fn encode_nv12_buffer(&mut self, nv12: &[u8], force_idr: bool) -> Result<Vec<EncodedPacket>> {
        let expected_len = (self.opts.width as usize) * (self.opts.height as usize) * 3 / 2;
        ensure!(nv12.len() >= expected_len, "NV12 buffer too small");
        if self.fallen_back {
            let mut fb = self
                .fallback
                .lock()
                .map_err(|_| anyhow!("oneVPL fallback mutex poisoned"))?;
            let enc = fb
                .as_mut()
                .ok_or_else(|| anyhow!("oneVPL fallback encoder missing"))?;
            return enc.encode_nv12_buffer(nv12, force_idr);
        }

        let tex = self.ensure_staging_nv12_texture()?;
        unsafe {
            self.d3d_context.UpdateSubresource(
                &tex,
                0,
                None,
                nv12.as_ptr() as *const _,
                self.opts.width,
                0,
            );
            self.d3d_context.Flush();
        }
        self.encode_d3d11_texture(&tex, force_idr)
    }

    fn encode_bgra(
        &mut self,
        bgra: &[u8],
        src_w: u32,
        src_h: u32,
        src_stride: usize,
        force_idr: bool,
    ) -> Result<Vec<EncodedPacket>> {
        if self.fallen_back {
            let mut fb = self
                .fallback
                .lock()
                .map_err(|_| anyhow!("oneVPL fallback mutex poisoned"))?;
            let enc = fb
                .as_mut()
                .ok_or_else(|| anyhow!("oneVPL fallback encoder missing"))?;
            return enc.encode_bgra(bgra, src_w, src_h, src_stride, force_idr);
        }
        let mut nv12 = Vec::new();
        crate::color::bgra_to_nv12_bt709(
            bgra,
            src_w,
            src_h,
            src_stride,
            self.opts.width,
            self.opts.height,
            &mut nv12,
        );
        self.encode_nv12_buffer(&nv12, force_idr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onevpl_c_abi_struct_sizes_and_offsets_match_spec() {
        assert_eq!(size_of::<mfxVersion>(), 4);
        assert_eq!(size_of::<mfxStructVersion>(), 4);
        assert_eq!(size_of::<mfxExtBuffer>(), 8);
        assert_eq!(size_of::<mfxFrameId>(), 8);
        assert_eq!(size_of::<mfxFrameInfo>(), 68);
        assert_eq!(offset_of!(mfxFrameInfo, FourCC), 32);
        assert_eq!(offset_of!(mfxFrameInfo, Width), 36);
        assert_eq!(offset_of!(mfxFrameInfo, Height), 38);
        assert_eq!(offset_of!(mfxFrameInfo, FrameRateExtN), 48);
        assert_eq!(offset_of!(mfxFrameInfo, ChromaFormat), 64);

        assert_eq!(size_of::<mfxInfoMFX>(), 136);
        assert_eq!(offset_of!(mfxInfoMFX, FrameInfo), 32);
        assert_eq!(offset_of!(mfxInfoMFX, CodecId), 100);
        assert_eq!(offset_of!(mfxInfoMFX, GopRefDist), 114);
        assert_eq!(offset_of!(mfxInfoMFX, TargetKbps), 126);

        assert_eq!(size_of::<mfxVideoParam>(), 208);
        assert_eq!(offset_of!(mfxVideoParam, AsyncDepth), 14);
        assert_eq!(offset_of!(mfxVideoParam, inner), 16);
        assert_eq!(offset_of!(mfxVideoParam, IOPattern), 186);
        assert_eq!(offset_of!(mfxVideoParam, ExtParam), 192);
        assert_eq!(offset_of!(mfxVideoParam, NumExtParam), 200);

        assert_eq!(size_of::<mfxExtCodingOption>(), 64);
        assert_eq!(offset_of!(mfxExtCodingOption, RateDistortionOpt), 10);
        assert_eq!(offset_of!(mfxExtCodingOption, MaxDecFrameBuffering), 54);

        assert_eq!(size_of::<mfxFrameData>(), 96);
        assert_eq!(offset_of!(mfxFrameData, TimeStamp), 32);
        assert_eq!(offset_of!(mfxFrameData, Y), 48);
        assert_eq!(offset_of!(mfxFrameData, UV), 56);
        assert_eq!(offset_of!(mfxFrameData, MemId), 80);

        assert_eq!(size_of::<mfxFrameSurface1>(), 184);
        assert_eq!(offset_of!(mfxFrameSurface1, Info), 16);
        assert_eq!(offset_of!(mfxFrameSurface1, Data), 88);

        assert_eq!(size_of::<mfxBitstream>(), 72);
        assert_eq!(offset_of!(mfxBitstream, TimeStamp), 32);
        assert_eq!(offset_of!(mfxBitstream, Data), 40);
        assert_eq!(offset_of!(mfxBitstream, DataLength), 52);

        assert_eq!(size_of::<mfxEncodeCtrl>(), 56);
        assert_eq!(size_of::<mfxVariant>(), 16);
        assert_eq!(offset_of!(mfxVariant, Type), 4);
        assert_eq!(offset_of!(mfxVariant, Data), 8);
    }

    #[test]
    fn onevpl_session_ext_ptrs_survive_move_into_mutex() {
        unsafe extern "C" fn stub_close(_session: mfxSession) -> mfxStatus {
            MFX_ERR_NONE
        }
        unsafe extern "C" fn stub_set_handle(
            _session: mfxSession,
            _type: u32,
            _hdl: mfxHDL,
        ) -> mfxStatus {
            MFX_ERR_NONE
        }
        unsafe extern "C" fn stub_sync(
            _session: mfxSession,
            _syncp: mfxSyncPoint,
            _wait: mfxU32,
        ) -> mfxStatus {
            MFX_ERR_NONE
        }
        unsafe extern "C" fn stub_param(
            _session: mfxSession,
            _par: *mut mfxVideoParam,
        ) -> mfxStatus {
            MFX_ERR_NONE
        }
        unsafe extern "C" fn stub_encode(
            _session: mfxSession,
            _ctrl: *mut mfxEncodeCtrl,
            _surface: *mut mfxFrameSurface1,
            _bs: *mut mfxBitstream,
            _syncp: *mut mfxSyncPoint,
        ) -> mfxStatus {
            MFX_ERR_NONE
        }

        static STUB_LIB: OneVplLibrary = OneVplLibrary {
            _module: HMODULE(null_mut()),
            dll_name: "stub.dll",
            mfx_load: None,
            mfx_unload: None,
            mfx_create_config: None,
            mfx_set_filter: None,
            mfx_create_session: None,
            mfx_init_ex: None,
            mfx_close: stub_close,
            set_handle: stub_set_handle,
            set_frame_allocator: None,
            sync_op: stub_sync,
            encode_query: None,
            encode_init: stub_param,
            encode_reset: stub_param,
            encode_close: stub_close,
            encode_frame_async: stub_encode,
        };

        #[inline(never)]
        fn build_and_move_session() -> (OneVplSession, *const *mut mfxExtBuffer, *const mfxExtBuffer)
        {
            let mut sess = OneVplSession {
                lib: &STUB_LIB,
                loader: null_mut(),
                session: null_mut(),
                encode_initialized: false,
                video_param: mfxVideoParam::default(),
                ext_coding_opt: Box::new(mfxExtCodingOption::default()),
                ext_ptrs: Box::new([null_mut()]),
                allocator: Box::new(mfxFrameAllocator {
                    pthis: null_mut(),
                    Alloc: Some(vpl_alloc_stub),
                    Lock: Some(vpl_lock_stub),
                    Unlock: Some(vpl_unlock_stub),
                    GetHDL: Some(vpl_get_hdl),
                    Free: Some(vpl_free_stub),
                    reserved: [0; 4],
                }),
                bitstream_buf: Vec::new(),
                codec: VideoCodecKind::Hevc,
                width: 1920,
                height: 1080,
                fps: 60,
                bitrate_kbps: 8000,
                frame_pts_index: 0,
                force_next_idr: false,
                cached_vps: None,
                cached_sps: None,
                cached_pps: None,
            };
            OneVplEncoder::build_video_param(&mut sess, 1920, 1080, 60, 8000);
            let ext_ptrs_addr = sess.ext_ptrs.as_ptr();
            let coding_opt_addr =
                (&*sess.ext_coding_opt as *const mfxExtCodingOption).cast::<mfxExtBuffer>();
            (sess, ext_ptrs_addr, coding_opt_addr)
        }

        // 跨越函数栈帧 move 后再移入 Mutex，验证堆指针始终稳定有效
        let (sess, expected_ext_ptrs_addr, expected_coding_opt_addr) = build_and_move_session();
        let mutex = Mutex::new(Some(sess));
        let mut guard = mutex.lock().unwrap();
        let inner = guard.as_mut().unwrap();

        assert_eq!(inner.video_param.NumExtParam, 1);
        assert_eq!(
            inner.video_param.ExtParam as *const *mut mfxExtBuffer,
            expected_ext_ptrs_addr
        );
        assert_eq!(inner.video_param.ExtParam, inner.ext_ptrs.as_mut_ptr());
        assert_eq!(
            inner.ext_ptrs[0] as *const mfxExtBuffer,
            expected_coding_opt_addr
        );

        unsafe {
            let ext_ptr = *inner.video_param.ExtParam;
            assert_eq!(ext_ptr, inner.ext_ptrs[0]);
            let hdr = &*ext_ptr;
            assert_eq!(hdr.BufferId, MFX_EXTBUFF_CODING_OPTION);
            assert_eq!(hdr.BufferSz, size_of::<mfxExtCodingOption>() as u32);
        }

        // 显式调用 refresh_ext_ptrs 后同样保持一致
        inner.refresh_ext_ptrs();
        assert_eq!(inner.video_param.ExtParam, inner.ext_ptrs.as_mut_ptr());
        assert_eq!(
            inner.ext_ptrs[0] as *const mfxExtBuffer,
            expected_coding_opt_addr
        );
    }

    #[test]
    fn onevpl_tdr_device_lost_error_is_typed_and_recoverable() {
        let err = anyhow!(crate::GpuDeviceLostError {
            stage: "onevpl_encode_frame_async",
            hr: crate::DXGI_ERROR_DEVICE_HUNG_HR,
            removed_reason: Some(crate::DXGI_ERROR_DEVICE_HUNG_HR),
        });
        assert!(err.downcast_ref::<crate::GpuDeviceLostError>().is_some());
        assert!(err.to_string().contains("DXGI_ERROR_DEVICE_HUNG"));
    }
}
