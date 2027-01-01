//! 原生 AMD AMF（Advanced Media Framework）D3D11 零拷贝低延迟硬件视频编码后端（Node D1）。
//!
//! - 纯动态加载 `amfrt64.dll`（`AMFQueryVersion` + `AMFInit`），零外部 crate 依赖；
//! - 严格校验输入 `ID3D11Device` 对应 DXGI 适配器 `VendorId == 0x1002`（AMD），防止跨厂商误绑；
//! - `InitDX11` 同卡显存零拷贝、`ULTRA_LOW_LATENCY`、`LowLatencyInternal`（`POC=2`）、`MaxNumRefFrames=1`、
//!   `BFramesPattern=0`、CBR/VBR、`SetProperty` 无重建毫秒级热调码率与 QP；
//! - **GAP-02 内部惰性回落闭环**：首帧编码超过 `30 ms` 预算或发生任意驱动异常时，同步释放全部
//!   AMF 句柄并懒初始化同设备 `MfDualSlotEncoder`，当场完成当前帧编码返回 `Ok(packets)`（0 丢帧无感切换）。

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

pub const AMD_VENDOR_ID: u32 = 0x1002;
pub const AMF_FIRST_FRAME_TIMEOUT_MS: u64 = 30;
const AMF_STEADY_OUTPUT_TIMEOUT_MS: u64 = 120;

// ============================================================================
// AMF C ABI 基础类型、常量与结构体定义（GPUOpen AMF v1.4+ 兼容布局）
// ============================================================================

pub type amf_int32 = i32;
pub type amf_uint32 = u32;
pub type amf_int64 = i64;
pub type amf_uint64 = u64;
pub type amf_long = i32; // Windows LLP64 `long`
pub type amf_size = usize;
pub type amf_pts = i64;
pub type amf_bool = u8;
pub type amf_handle = *mut c_void;
pub type AMF_RESULT = i32;

pub const AMF_OK: AMF_RESULT = 0;
pub const AMF_FAIL: AMF_RESULT = 1;
pub const AMF_NOT_SUPPORTED: AMF_RESULT = 10;
pub const AMF_EOF: AMF_RESULT = 23;
pub const AMF_REPEAT: AMF_RESULT = 24;
pub const AMF_INPUT_FULL: AMF_RESULT = 25;

pub const AMF_FULL_VERSION: u64 = (1u64 << 48) | (4u64 << 32) | (33u64 << 16);

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AMFGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data41: u8,
    pub data42: u8,
    pub data43: u8,
    pub data44: u8,
    pub data45: u8,
    pub data46: u8,
    pub data47: u8,
    pub data48: u8,
}

pub const IID_AMF_BUFFER: AMFGuid = AMFGuid {
    data1: 0xb04b_7248,
    data2: 0xb6f0,
    data3: 0x4321,
    data41: 0xb6,
    data42: 0x91,
    data43: 0xba,
    data44: 0xa4,
    data45: 0x74,
    data46: 0x0f,
    data47: 0x9f,
    data48: 0xcb,
};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AMFRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AMFSize {
    pub width: i32,
    pub height: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AMFPoint {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AMFRate {
    pub num: u32,
    pub den: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AMFRatio {
    pub num: u32,
    pub den: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AMFColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

pub const AMF_VARIANT_EMPTY: i32 = 0;
pub const AMF_VARIANT_BOOL: i32 = 1;
pub const AMF_VARIANT_INT64: i32 = 2;
pub const AMF_VARIANT_DOUBLE: i32 = 3;
pub const AMF_VARIANT_RECT: i32 = 4;
pub const AMF_VARIANT_SIZE: i32 = 5;
pub const AMF_VARIANT_POINT: i32 = 6;
pub const AMF_VARIANT_RATE: i32 = 7;
pub const AMF_VARIANT_RATIO: i32 = 8;
pub const AMF_VARIANT_COLOR: i32 = 9;
pub const AMF_VARIANT_STRING: i32 = 10;
pub const AMF_VARIANT_WSTRING: i32 = 11;
pub const AMF_VARIANT_INTERFACE: i32 = 12;

#[repr(C)]
#[derive(Clone, Copy)]
pub union AMFVariantUnion {
    pub bool_value: amf_bool,
    pub int64_value: amf_int64,
    pub double_value: f64,
    pub rect_value: AMFRect,
    pub size_value: AMFSize,
    pub point_value: AMFPoint,
    pub rate_value: AMFRate,
    pub ratio_value: AMFRatio,
    pub color_value: AMFColor,
    pub string_value: *mut u8,
    pub wstring_value: *mut u16,
    pub interface_value: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AMFVariantStruct {
    pub var_type: i32,
    pub _pad: u32,
    pub payload: AMFVariantUnion,
}

impl AMFVariantStruct {
    #[inline]
    pub fn from_bool(v: bool) -> Self {
        Self {
            var_type: AMF_VARIANT_BOOL,
            _pad: 0,
            payload: AMFVariantUnion {
                bool_value: u8::from(v),
            },
        }
    }

    #[inline]
    pub fn from_int64(v: i64) -> Self {
        Self {
            var_type: AMF_VARIANT_INT64,
            _pad: 0,
            payload: AMFVariantUnion { int64_value: v },
        }
    }

    #[inline]
    pub fn from_size(width: i32, height: i32) -> Self {
        Self {
            var_type: AMF_VARIANT_SIZE,
            _pad: 0,
            payload: AMFVariantUnion {
                size_value: AMFSize { width, height },
            },
        }
    }

    #[inline]
    pub fn from_rate(num: u32, den: u32) -> Self {
        Self {
            var_type: AMF_VARIANT_RATE,
            _pad: 0,
            payload: AMFVariantUnion {
                rate_value: AMFRate { num, den },
            },
        }
    }
}

pub const AMF_DX11_0: i32 = 110;
pub const AMF_DX11_1: i32 = 111;

pub const AMF_MEMORY_UNKNOWN: i32 = 0;
pub const AMF_MEMORY_HOST: i32 = 1;
pub const AMF_MEMORY_DX11: i32 = 3;

pub const AMF_SURFACE_UNKNOWN: i32 = 0;
pub const AMF_SURFACE_NV12: i32 = 1;
pub const AMF_SURFACE_BGRA: i32 = 3;

pub const AMF_DATA_BUFFER: i32 = 0;
pub const AMF_DATA_SURFACE: i32 = 1;

// AMF 视频编码参数枚举值
pub const AMF_VIDEO_ENCODER_USAGE_ULTRA_LOW_LATENCY: i64 = 1;
pub const AMF_VIDEO_ENCODER_QUALITY_PRESET_SPEED: i64 = 1;
pub const AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET_SPEED: i64 = 10;
pub const AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_CBR: i64 = 1;
pub const AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_PEAK_CONSTRAINED_VBR: i64 = 2;
pub const AMF_VIDEO_ENCODER_PICTURE_TYPE_IDR: i64 = 2;
pub const AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE_IDR_ALIGNED: i64 = 2;

// 编译期 C ABI 布局守卫
const _: () = {
    assert!(size_of::<AMFGuid>() == 16);
    assert!(size_of::<AMFRect>() == 16);
    assert!(size_of::<AMFSize>() == 8);
    assert!(size_of::<AMFRate>() == 8);
    assert!(size_of::<AMFVariantUnion>() == 16);
    assert!(size_of::<AMFVariantStruct>() == 24);
    assert!(offset_of!(AMFVariantStruct, var_type) == 0);
    assert!(offset_of!(AMFVariantStruct, payload) == 8);
};

// ============================================================================
// COM-like C Vtable 结构体定义
// ============================================================================

#[repr(C)]
pub struct AMFFactory {
    pub pVtbl: *const AMFFactoryVtbl,
}

#[repr(C)]
pub struct AMFFactoryVtbl {
    pub CreateContext:
        unsafe extern "system" fn(pThis: *mut AMFFactory, ppContext: *mut *mut AMFContext) -> AMF_RESULT,
    pub CreateComponent: unsafe extern "system" fn(
        pThis: *mut AMFFactory,
        pContext: *mut AMFContext,
        id: *const u16,
        ppComponent: *mut *mut AMFComponent,
    ) -> AMF_RESULT,
    pub SetCacheFolder:
        unsafe extern "system" fn(pThis: *mut AMFFactory, path: *const u16) -> AMF_RESULT,
    pub GetCacheFolder: unsafe extern "system" fn(pThis: *mut AMFFactory) -> *const u16,
    pub GetDebug:
        unsafe extern "system" fn(pThis: *mut AMFFactory, ppDebug: *mut *mut c_void) -> AMF_RESULT,
    pub GetTrace:
        unsafe extern "system" fn(pThis: *mut AMFFactory, ppTrace: *mut *mut c_void) -> AMF_RESULT,
    pub GetPrograms: unsafe extern "system" fn(
        pThis: *mut AMFFactory,
        ppPrograms: *mut *mut c_void,
    ) -> AMF_RESULT,
}

#[repr(C)]
pub struct AMFContext {
    pub pVtbl: *const AMFContextVtbl,
}

#[repr(C)]
pub struct AMFContextVtbl {
    // AMFInterface (0..2)
    pub Acquire: unsafe extern "system" fn(pThis: *mut AMFContext) -> amf_long,
    pub Release: unsafe extern "system" fn(pThis: *mut AMFContext) -> amf_long,
    pub QueryInterface: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        interfaceID: *const AMFGuid,
        ppInterface: *mut *mut c_void,
    ) -> AMF_RESULT,
    // AMFPropertyStorage (3..12)
    pub SetProperty: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        name: *const u16,
        value: AMFVariantStruct,
    ) -> AMF_RESULT,
    pub GetProperty: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        name: *const u16,
        pValue: *mut AMFVariantStruct,
    ) -> AMF_RESULT,
    pub HasProperty: unsafe extern "system" fn(pThis: *mut AMFContext, name: *const u16) -> amf_bool,
    pub GetPropertyCount: unsafe extern "system" fn(pThis: *mut AMFContext) -> amf_size,
    pub GetPropertyAt: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        index: amf_size,
        name: *mut u16,
        nameSize: amf_size,
        pValue: *mut AMFVariantStruct,
    ) -> AMF_RESULT,
    pub Clear: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub AddTo: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        pDest: *mut c_void,
        deep: amf_bool,
        overwrite: amf_bool,
    ) -> AMF_RESULT,
    pub CopyTo: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        pDest: *mut c_void,
        deep: amf_bool,
    ) -> AMF_RESULT,
    pub AddObserver: unsafe extern "system" fn(pThis: *mut AMFContext, pObserver: *mut c_void),
    pub RemoveObserver: unsafe extern "system" fn(pThis: *mut AMFContext, pObserver: *mut c_void),
    // AMFContext (13..40)
    pub Terminate: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub InitDX9:
        unsafe extern "system" fn(pThis: *mut AMFContext, pDX9Device: *mut c_void) -> AMF_RESULT,
    pub GetDX9Device:
        unsafe extern "system" fn(pThis: *mut AMFContext, dxVersionRequired: i32) -> *mut c_void,
    pub LockDX9: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub UnlockDX9: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub InitDX11: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        pDX11Device: *mut c_void,
        dxVersionRequired: i32,
    ) -> AMF_RESULT,
    pub GetDX11Device:
        unsafe extern "system" fn(pThis: *mut AMFContext, dxVersionRequired: i32) -> *mut c_void,
    pub LockDX11: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub UnlockDX11: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub InitOpenCL:
        unsafe extern "system" fn(pThis: *mut AMFContext, pCommandQueue: *mut c_void) -> AMF_RESULT,
    pub GetOpenCLContext: unsafe extern "system" fn(pThis: *mut AMFContext) -> *mut c_void,
    pub GetOpenCLCommandQueue: unsafe extern "system" fn(pThis: *mut AMFContext) -> *mut c_void,
    pub GetOpenCLDeviceID: unsafe extern "system" fn(pThis: *mut AMFContext) -> *mut c_void,
    pub GetOpenCLComputeFactory:
        unsafe extern "system" fn(pThis: *mut AMFContext, ppFactory: *mut *mut c_void) -> AMF_RESULT,
    pub InitOpenCLEx:
        unsafe extern "system" fn(pThis: *mut AMFContext, pDevice: *mut c_void) -> AMF_RESULT,
    pub LockOpenCL: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub UnlockOpenCL: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub InitOpenGL: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        hOpenGLContext: amf_handle,
        hWindow: amf_handle,
        hDC: amf_handle,
    ) -> AMF_RESULT,
    pub GetOpenGLContext: unsafe extern "system" fn(pThis: *mut AMFContext) -> amf_handle,
    pub GetOpenGLDrawable: unsafe extern "system" fn(pThis: *mut AMFContext) -> amf_handle,
    pub LockOpenGL: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub UnlockOpenGL: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub InitXV:
        unsafe extern "system" fn(pThis: *mut AMFContext, pXVDevice: *mut c_void) -> AMF_RESULT,
    pub GetXVDevice: unsafe extern "system" fn(pThis: *mut AMFContext) -> *mut c_void,
    pub LockXV: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub UnlockXV: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub InitGralloc:
        unsafe extern "system" fn(pThis: *mut AMFContext, pGrallocDevice: *mut c_void) -> AMF_RESULT,
    pub GetGrallocDevice: unsafe extern "system" fn(pThis: *mut AMFContext) -> *mut c_void,
    pub LockGralloc: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub UnlockGralloc: unsafe extern "system" fn(pThis: *mut AMFContext) -> AMF_RESULT,
    pub AllocBuffer: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        memType: i32,
        size: amf_size,
        ppBuffer: *mut *mut AMFBuffer,
    ) -> AMF_RESULT,
    pub AllocSurface: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        memType: i32,
        format: i32,
        width: amf_int32,
        height: amf_int32,
        ppSurface: *mut *mut AMFSurface,
    ) -> AMF_RESULT,
    pub AllocAudioBuffer: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        memType: i32,
        format: i32,
        samples: amf_int32,
        sampleRate: amf_int32,
        channels: amf_int32,
        ppAudioBuffer: *mut *mut c_void,
    ) -> AMF_RESULT,
    pub CreateBufferFromHostNative: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        pHostBuffer: *mut c_void,
        size: amf_size,
        ppBuffer: *mut *mut AMFBuffer,
        pObserver: *mut c_void,
    ) -> AMF_RESULT,
    pub CreateSurfaceFromHostNative: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        format: i32,
        width: amf_int32,
        height: amf_int32,
        hPitch: amf_int32,
        vPitch: amf_int32,
        pData: *mut c_void,
        ppSurface: *mut *mut AMFSurface,
        pObserver: *mut c_void,
    ) -> AMF_RESULT,
    pub CreateSurfaceFromDX9Native: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        pDX9Surface: *mut c_void,
        ppSurface: *mut *mut AMFSurface,
        pObserver: *mut c_void,
    ) -> AMF_RESULT,
    pub CreateSurfaceFromDX11Native: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        pDX11Surface: *mut c_void,
        ppSurface: *mut *mut AMFSurface,
        pObserver: *mut c_void,
    ) -> AMF_RESULT,
}

#[repr(C)]
pub struct AMFComponent {
    pub pVtbl: *const AMFComponentVtbl,
}

#[repr(C)]
pub struct AMFComponentVtbl {
    // AMFInterface (0..2)
    pub Acquire: unsafe extern "system" fn(pThis: *mut AMFComponent) -> amf_long,
    pub Release: unsafe extern "system" fn(pThis: *mut AMFComponent) -> amf_long,
    pub QueryInterface: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        interfaceID: *const AMFGuid,
        ppInterface: *mut *mut c_void,
    ) -> AMF_RESULT,
    // AMFPropertyStorage (3..12)
    pub SetProperty: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        name: *const u16,
        value: AMFVariantStruct,
    ) -> AMF_RESULT,
    pub GetProperty: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        name: *const u16,
        pValue: *mut AMFVariantStruct,
    ) -> AMF_RESULT,
    pub HasProperty:
        unsafe extern "system" fn(pThis: *mut AMFComponent, name: *const u16) -> amf_bool,
    pub GetPropertyCount: unsafe extern "system" fn(pThis: *mut AMFComponent) -> amf_size,
    pub GetPropertyAt: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        index: amf_size,
        name: *mut u16,
        nameSize: amf_size,
        pValue: *mut AMFVariantStruct,
    ) -> AMF_RESULT,
    pub Clear: unsafe extern "system" fn(pThis: *mut AMFComponent) -> AMF_RESULT,
    pub AddTo: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        pDest: *mut c_void,
        deep: amf_bool,
        overwrite: amf_bool,
    ) -> AMF_RESULT,
    pub CopyTo: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        pDest: *mut c_void,
        deep: amf_bool,
    ) -> AMF_RESULT,
    pub AddObserver: unsafe extern "system" fn(pThis: *mut AMFComponent, pObserver: *mut c_void),
    pub RemoveObserver: unsafe extern "system" fn(pThis: *mut AMFComponent, pObserver: *mut c_void),
    // AMFPropertyStorageEx (13..16)
    pub GetPropertiesInfoCount: unsafe extern "system" fn(pThis: *mut AMFComponent) -> amf_size,
    pub GetPropertyInfoAt: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        index: amf_size,
        ppInfo: *mut *const c_void,
    ) -> AMF_RESULT,
    pub GetPropertyInfo: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        name: *const u16,
        ppInfo: *mut *const c_void,
    ) -> AMF_RESULT,
    pub ValidateProperty: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        name: *const u16,
        value: AMFVariantStruct,
        pOutValidated: *mut AMFVariantStruct,
    ) -> AMF_RESULT,
    // AMFComponent (17..27)
    pub Init: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        format: i32,
        width: amf_int32,
        height: amf_int32,
    ) -> AMF_RESULT,
    pub ReInit: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        width: amf_int32,
        height: amf_int32,
    ) -> AMF_RESULT,
    pub Terminate: unsafe extern "system" fn(pThis: *mut AMFComponent) -> AMF_RESULT,
    pub Drain: unsafe extern "system" fn(pThis: *mut AMFComponent) -> AMF_RESULT,
    pub Flush: unsafe extern "system" fn(pThis: *mut AMFComponent) -> AMF_RESULT,
    pub SubmitInput:
        unsafe extern "system" fn(pThis: *mut AMFComponent, pData: *mut AMFData) -> AMF_RESULT,
    pub QueryOutput:
        unsafe extern "system" fn(pThis: *mut AMFComponent, ppData: *mut *mut AMFData) -> AMF_RESULT,
    pub GetContext: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        ppContext: *mut *mut AMFContext,
    ) -> AMF_RESULT,
    pub SetOutputDataAllocatorCB:
        unsafe extern "system" fn(pThis: *mut AMFComponent, callback: *mut c_void) -> AMF_RESULT,
    pub GetCaps:
        unsafe extern "system" fn(pThis: *mut AMFComponent, ppCaps: *mut *mut c_void) -> AMF_RESULT,
    pub Optimize:
        unsafe extern "system" fn(pThis: *mut AMFComponent, pCallback: *mut c_void) -> AMF_RESULT,
}

#[repr(C)]
pub struct AMFData {
    pub pVtbl: *const AMFDataVtbl,
}

#[repr(C)]
pub struct AMFDataVtbl {
    // AMFInterface (0..2)
    pub Acquire: unsafe extern "system" fn(pThis: *mut AMFData) -> amf_long,
    pub Release: unsafe extern "system" fn(pThis: *mut AMFData) -> amf_long,
    pub QueryInterface: unsafe extern "system" fn(
        pThis: *mut AMFData,
        interfaceID: *const AMFGuid,
        ppInterface: *mut *mut c_void,
    ) -> AMF_RESULT,
    // AMFPropertyStorage (3..12)
    pub SetProperty: unsafe extern "system" fn(
        pThis: *mut AMFData,
        name: *const u16,
        value: AMFVariantStruct,
    ) -> AMF_RESULT,
    pub GetProperty: unsafe extern "system" fn(
        pThis: *mut AMFData,
        name: *const u16,
        pValue: *mut AMFVariantStruct,
    ) -> AMF_RESULT,
    pub HasProperty: unsafe extern "system" fn(pThis: *mut AMFData, name: *const u16) -> amf_bool,
    pub GetPropertyCount: unsafe extern "system" fn(pThis: *mut AMFData) -> amf_size,
    pub GetPropertyAt: unsafe extern "system" fn(
        pThis: *mut AMFData,
        index: amf_size,
        name: *mut u16,
        nameSize: amf_size,
        pValue: *mut AMFVariantStruct,
    ) -> AMF_RESULT,
    pub Clear: unsafe extern "system" fn(pThis: *mut AMFData) -> AMF_RESULT,
    pub AddTo: unsafe extern "system" fn(
        pThis: *mut AMFData,
        pDest: *mut c_void,
        deep: amf_bool,
        overwrite: amf_bool,
    ) -> AMF_RESULT,
    pub CopyTo: unsafe extern "system" fn(
        pThis: *mut AMFData,
        pDest: *mut c_void,
        deep: amf_bool,
    ) -> AMF_RESULT,
    pub AddObserver: unsafe extern "system" fn(pThis: *mut AMFData, pObserver: *mut c_void),
    pub RemoveObserver: unsafe extern "system" fn(pThis: *mut AMFData, pObserver: *mut c_void),
    // AMFData (13..22)
    pub GetMemoryType: unsafe extern "system" fn(pThis: *mut AMFData) -> i32,
    pub Duplicate: unsafe extern "system" fn(
        pThis: *mut AMFData,
        memType: i32,
        ppData: *mut *mut AMFData,
    ) -> AMF_RESULT,
    pub Convert: unsafe extern "system" fn(pThis: *mut AMFData, memType: i32) -> AMF_RESULT,
    pub Interop: unsafe extern "system" fn(pThis: *mut AMFData, memType: i32) -> AMF_RESULT,
    pub GetDataType: unsafe extern "system" fn(pThis: *mut AMFData) -> i32,
    pub IsReusable: unsafe extern "system" fn(pThis: *mut AMFData) -> amf_bool,
    pub SetPts: unsafe extern "system" fn(pThis: *mut AMFData, pts: amf_pts),
    pub GetPts: unsafe extern "system" fn(pThis: *mut AMFData) -> amf_pts,
    pub SetDuration: unsafe extern "system" fn(pThis: *mut AMFData, duration: amf_pts),
    pub GetDuration: unsafe extern "system" fn(pThis: *mut AMFData) -> amf_pts,
}

#[repr(C)]
pub struct AMFBuffer {
    pub pVtbl: *const AMFBufferVtbl,
}

#[repr(C)]
pub struct AMFBufferVtbl {
    pub base: AMFDataVtbl,
    pub SetSize: unsafe extern "system" fn(pThis: *mut AMFBuffer, newSize: amf_size) -> AMF_RESULT,
    pub GetSize: unsafe extern "system" fn(pThis: *mut AMFBuffer) -> amf_size,
    pub GetNative: unsafe extern "system" fn(pThis: *mut AMFBuffer) -> *mut c_void,
    pub AddObserver_Buffer:
        unsafe extern "system" fn(pThis: *mut AMFBuffer, pObserver: *mut c_void),
    pub RemoveObserver_Buffer:
        unsafe extern "system" fn(pThis: *mut AMFBuffer, pObserver: *mut c_void),
}

#[repr(C)]
pub struct AMFSurface {
    pub pVtbl: *const AMFSurfaceVtbl,
}

#[repr(C)]
pub struct AMFSurfaceVtbl {
    pub base: AMFDataVtbl,
    pub GetFormat: unsafe extern "system" fn(pThis: *mut AMFSurface) -> i32,
    pub GetPlanesCount: unsafe extern "system" fn(pThis: *mut AMFSurface) -> amf_size,
    pub GetPlaneAt:
        unsafe extern "system" fn(pThis: *mut AMFSurface, index: amf_size) -> *mut c_void,
    pub GetPlane: unsafe extern "system" fn(pThis: *mut AMFSurface, planeType: i32) -> *mut c_void,
    pub GetFrameType: unsafe extern "system" fn(pThis: *mut AMFSurface) -> i32,
    pub SetFrameType: unsafe extern "system" fn(pThis: *mut AMFSurface, frameType: i32),
    pub SetCrop: unsafe extern "system" fn(
        pThis: *mut AMFSurface,
        x: amf_int32,
        y: amf_int32,
        width: amf_int32,
        height: amf_int32,
    ) -> AMF_RESULT,
    pub CopySurfaceRegion: unsafe extern "system" fn(
        pThis: *mut AMFSurface,
        pDest: *mut AMFSurface,
        dstX: amf_int32,
        dstY: amf_int32,
        srcX: amf_int32,
        srcY: amf_int32,
        width: amf_int32,
        height: amf_int32,
    ) -> AMF_RESULT,
    pub AddObserver_Surface:
        unsafe extern "system" fn(pThis: *mut AMFSurface, pObserver: *mut c_void),
    pub RemoveObserver_Surface:
        unsafe extern "system" fn(pThis: *mut AMFSurface, pObserver: *mut c_void),
}

// ============================================================================
// 动态加载 amfrt64.dll 与适配器探测
// ============================================================================

type AMFQueryVersionFn = unsafe extern "system" fn(pVersion: *mut u64) -> AMF_RESULT;
type AMFInitFn =
    unsafe extern "system" fn(version: u64, ppFactory: *mut *mut AMFFactory) -> AMF_RESULT;

struct AmfRuntime {
    _module: HMODULE,
    version: u64,
    factory: *mut AMFFactory,
}

unsafe impl Send for AmfRuntime {}
unsafe impl Sync for AmfRuntime {}

static AMF_RUNTIME: OnceLock<std::result::Result<AmfRuntime, String>> = OnceLock::new();

fn load_amf_runtime() -> Result<&'static AmfRuntime> {
    let res = AMF_RUNTIME.get_or_init(|| unsafe {
        let wide: Vec<u16> = "amfrt64.dll\0".encode_utf16().collect();
        let module = LoadLibraryW(PCWSTR(wide.as_ptr()))
            .map_err(|e| format!("LoadLibraryW(amfrt64.dll) failed: {e}"))?;

        let query_ver_raw = GetProcAddress(module, s!("AMFQueryVersion"))
            .ok_or_else(|| "amfrt64.dll missing AMFQueryVersion export".to_string())?;
        let query_ver: AMFQueryVersionFn = std::mem::transmute(query_ver_raw);

        let init_raw = GetProcAddress(module, s!("AMFInit"))
            .ok_or_else(|| "amfrt64.dll missing AMFInit export".to_string())?;
        let amf_init: AMFInitFn = std::mem::transmute(init_raw);

        let mut version = 0u64;
        let q_res = query_ver(&mut version);
        if q_res != AMF_OK || version == 0 {
            version = AMF_FULL_VERSION;
        }

        let mut factory: *mut AMFFactory = null_mut();
        let init_res = amf_init(version, &mut factory);
        if init_res != AMF_OK || factory.is_null() {
            // 某些旧版 amfrt64.dll 需以标准 SDK 基线版本 1.4.33 握手
            factory = null_mut();
            let fallback_res = amf_init(AMF_FULL_VERSION, &mut factory);
            if fallback_res != AMF_OK || factory.is_null() {
                return Err(format!(
                    "AMFInit(ver=0x{version:x}) failed with AMF_RESULT={init_res} (fallback={fallback_res})"
                ));
            }
            version = AMF_FULL_VERSION;
        }

        Ok(AmfRuntime {
            _module: module,
            version,
            factory,
        })
    });

    match res {
        Ok(rt) => Ok(rt),
        Err(msg) => Err(anyhow!("{msg}")),
    }
}

/// 探测本机 `amfrt64.dll` 是否存在并可初始化，返回 `(major, minor, release, build)`。
pub fn probe_amf_version() -> Option<(u16, u16, u16, u16)> {
    let rt = load_amf_runtime().ok()?;
    Some((
        ((rt.version >> 48) & 0xFFFF) as u16,
        ((rt.version >> 32) & 0xFFFF) as u16,
        ((rt.version >> 16) & 0xFFFF) as u16,
        (rt.version & 0xFFFF) as u16,
    ))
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

/// 判断 `ID3D11Device` 是否属于 AMD 适配器（`VendorId == 0x1002`）。
pub fn is_amd_d3d11_device(device: &ID3D11Device) -> bool {
    query_d3d11_vendor_luid(device).is_some_and(|(vid, _)| vid == AMD_VENDOR_ID)
}

/// 在本机首张非软件 AMD DXGI 适配器上创建启用多线程保护与视频支持的 `ID3D11Device`。
pub fn create_amd_d3d11_device() -> Option<ID3D11Device> {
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
            if desc.VendorId != AMD_VENDOR_ID {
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
// RAII 句柄封装与属性辅助
// ============================================================================

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct AmfContextGuard(*mut AMFContext);
impl Drop for AmfContextGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = ((*(*self.0).pVtbl).Terminate)(self.0);
                let _ = ((*(*self.0).pVtbl).Release)(self.0);
            }
            self.0 = null_mut();
        }
    }
}

struct AmfComponentGuard(*mut AMFComponent);
impl Drop for AmfComponentGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = ((*(*self.0).pVtbl).Terminate)(self.0);
                let _ = ((*(*self.0).pVtbl).Release)(self.0);
            }
            self.0 = null_mut();
        }
    }
}

struct AmfDataGuard(*mut AMFData);
impl Drop for AmfDataGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = ((*(*self.0).pVtbl).Release)(self.0);
            }
            self.0 = null_mut();
        }
    }
}

struct AmfSurfaceGuard(*mut AMFSurface);
impl Drop for AmfSurfaceGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = ((*(*self.0).pVtbl).base.Release)(self.0 as *mut AMFData);
            }
            self.0 = null_mut();
        }
    }
}

struct AmfBufferGuard(*mut AMFBuffer);
impl Drop for AmfBufferGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = ((*(*self.0).pVtbl).base.Release)(self.0 as *mut AMFData);
            }
            self.0 = null_mut();
        }
    }
}

unsafe fn set_component_prop(
    comp: *mut AMFComponent,
    key: &str,
    val: AMFVariantStruct,
) -> AMF_RESULT {
    let w = to_wide_null(key);
    ((*(*comp).pVtbl).SetProperty)(comp, w.as_ptr(), val)
}

unsafe fn set_surface_prop(
    surf: *mut AMFSurface,
    key: &str,
    val: AMFVariantStruct,
) -> AMF_RESULT {
    let w = to_wide_null(key);
    ((*(*surf).pVtbl).base.SetProperty)(surf as *mut AMFData, w.as_ptr(), val)
}

// ============================================================================
// AmfEncoder 公共配置、内部会话状态与 GAP-02 惰性回落闭环
// ============================================================================

#[derive(Clone, Copy, Debug)]
pub struct AmfEncoderOptions {
    pub codec: VideoCodecKind,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub full_range_bt709: bool,
    pub allow_sw_fallback: bool,
}

struct AmfSession {
    component: AmfComponentGuard,
    context: AmfContextGuard,
    codec: VideoCodecKind,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    frame_pts_index: i64,
    force_next_idr: bool,
    cached_vps: Option<Vec<u8>>,
    cached_sps: Option<Vec<u8>>,
    cached_pps: Option<Vec<u8>>,
}

unsafe impl Send for AmfSession {}

#[derive(Clone, Copy, Debug, Default)]
struct TestFaultInjection {
    force_error: bool,
    artificial_delay: Duration,
}

pub struct AmfEncoder {
    device: ID3D11Device,
    d3d_context: ID3D11DeviceContext,
    adapter_luid: LUID,
    opts: AmfEncoderOptions,
    amf_name: String,
    active_name: String,
    active_hw: bool,
    active_zero_copy: bool,
    fallen_back: bool,
    fallback_reason: Option<String>,
    first_frame_completed: bool,
    first_frame_timeout: Duration,
    test_fault: TestFaultInjection,
    session: Mutex<Option<AmfSession>>,
    fallback: Mutex<Option<MfDualSlotEncoder>>,
    staging_nv12_default: Option<ID3D11Texture2D>,
    readback_nv12_staging: Option<(ID3D11Texture2D, u32, u32)>,
}

unsafe impl Send for AmfEncoder {}

impl AmfEncoder {
    /// 基于调用方 `ID3D11Device` 创建原生 AMD AMF 零拷贝编码器。
    ///
    /// 强制校验输入设备属于 AMD（`VendorId == 0x1002`），以匹配同卡显存并阻止跨厂商误初始化。
    pub fn new_on_d3d11(device: &ID3D11Device, mut opts: AmfEncoderOptions) -> Result<Self> {
        ensure!(
            matches!(opts.codec, VideoCodecKind::H264 | VideoCodecKind::Hevc),
            "AMD AMF native backend supports H.264 and HEVC (got {})",
            opts.codec.label()
        );
        let (vendor_id, adapter_luid) = query_d3d11_vendor_luid(device)
            .ok_or_else(|| anyhow!("failed to query DXGI adapter VendorId for D3D11 device"))?;
        ensure!(
            vendor_id == AMD_VENDOR_ID,
            "D3D11 device VendorId 0x{vendor_id:04X} is not AMD (0x1002)"
        );

        opts.width = (opts.width.max(64)) & !1;
        opts.height = (opts.height.max(64)) & !1;
        opts.fps = opts.fps.clamp(5, 144);
        opts.bitrate_kbps = opts.bitrate_kbps.clamp(400, 100_000);

        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        let d3d_context = unsafe { device.GetImmediateContext()? };
        let rt = load_amf_runtime()?;

        let mut raw_ctx: *mut AMFContext = null_mut();
        let res = unsafe { ((*(*rt.factory).pVtbl).CreateContext)(rt.factory, &mut raw_ctx) };
        if res != AMF_OK || raw_ctx.is_null() {
            bail!("AMFFactory::CreateContext failed: AMF_RESULT={res}");
        }
        let ctx_guard = AmfContextGuard(raw_ctx);

        let dx_res =
            unsafe { ((*(*ctx_guard.0).pVtbl).InitDX11)(ctx_guard.0, device.as_raw(), AMF_DX11_0) };
        if dx_res != AMF_OK {
            bail!("AMFContext::InitDX11 failed: AMF_RESULT={dx_res}");
        }

        let comp_id = match opts.codec {
            VideoCodecKind::H264 => "AMFVideoEncoderVCE_AVC",
            VideoCodecKind::Hevc => "AMFVideoEncoderHW_HEVC",
            VideoCodecKind::Av1 => unreachable!(),
        };
        let comp_id_w = to_wide_null(comp_id);
        let mut raw_comp: *mut AMFComponent = null_mut();
        let comp_res = unsafe {
            ((*(*rt.factory).pVtbl).CreateComponent)(
                rt.factory,
                ctx_guard.0,
                comp_id_w.as_ptr(),
                &mut raw_comp,
            )
        };
        if comp_res != AMF_OK || raw_comp.is_null() {
            bail!("AMFFactory::CreateComponent({comp_id}) failed: AMF_RESULT={comp_res}");
        }
        let comp_guard = AmfComponentGuard(raw_comp);

        Self::configure_component_properties(
            comp_guard.0,
            opts.codec,
            opts.width,
            opts.height,
            opts.fps,
            opts.bitrate_kbps,
            18,
            42,
        );

        let init_res = unsafe {
            ((*(*comp_guard.0).pVtbl).Init)(
                comp_guard.0,
                AMF_SURFACE_NV12,
                opts.width as i32,
                opts.height as i32,
            )
        };
        if init_res != AMF_OK {
            bail!(
                "AMFComponent::Init({}, {}x{}) failed: AMF_RESULT={init_res}",
                comp_id,
                opts.width,
                opts.height
            );
        }

        let amf_name = format!(
            "AMD AMF Native ULL ({}, LUID {:x}:{:x})",
            opts.codec.label(),
            adapter_luid.HighPart,
            adapter_luid.LowPart
        );
        let session = AmfSession {
            component: comp_guard,
            context: ctx_guard,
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

        tracing::info!(
            encoder = %amf_name,
            codec = opts.codec.label(),
            width = opts.width,
            height = opts.height,
            fps = opts.fps,
            bitrate_kbps = opts.bitrate_kbps,
            "AMD AMF Native DX11 zero-copy encoder ready"
        );

        Ok(Self {
            device: device.clone(),
            d3d_context,
            adapter_luid,
            opts,
            active_name: amf_name.clone(),
            amf_name,
            active_hw: true,
            active_zero_copy: true,
            fallen_back: false,
            fallback_reason: None,
            first_frame_completed: false,
            first_frame_timeout: Duration::from_millis(AMF_FIRST_FRAME_TIMEOUT_MS),
            test_fault: TestFaultInjection::default(),
            session: Mutex::new(Some(session)),
            fallback: Mutex::new(None),
            staging_nv12_default: None,
            readback_nv12_staging: None,
        })
    }

    pub fn fps(&self) -> u32 {
        self.opts.fps
    }

    pub fn adapter_luid(&self) -> LUID {
        self.adapter_luid
    }

    pub fn is_fallen_back(&self) -> bool {
        self.fallen_back
    }

    pub fn fallback_reason(&self) -> Option<&str> {
        self.fallback_reason.as_deref()
    }

    /// 供门禁测试调整首帧超时阈值，验证超阈值立即触发无感回落。
    pub fn set_first_frame_timeout_for_test(&mut self, timeout: Duration) {
        self.first_frame_timeout = timeout;
    }

    /// 供门禁测试注入首帧延迟或驱动异常，确定性验证 GAP-02 零丢帧回落闭环。
    pub fn inject_fault_for_test(&mut self, force_error: bool, artificial_delay: Duration) {
        self.test_fault = TestFaultInjection {
            force_error,
            artificial_delay,
        };
    }

    #[allow(clippy::too_many_arguments)]
    fn configure_component_properties(
        comp: *mut AMFComponent,
        codec: VideoCodecKind,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        min_qp: u32,
        max_qp: u32,
    ) {
        let bitrate_bps = i64::from(bitrate_kbps.clamp(400, 100_000)) * 1000;
        let peak_bps = ((bitrate_bps * 5) / 4).min(120_000_000);
        let idr_frames = i64::from(fps.clamp(5, 144)) * 4;
        let min_qp = i64::from(min_qp.clamp(0, 51));
        let max_qp = i64::from(max_qp.clamp(min_qp as u32, 51));

        unsafe {
            match codec {
                VideoCodecKind::H264 => {
                    let _ = set_component_prop(
                        comp,
                        "Usage",
                        AMFVariantStruct::from_int64(AMF_VIDEO_ENCODER_USAGE_ULTRA_LOW_LATENCY),
                    );
                    let _ = set_component_prop(
                        comp,
                        "QualityPreset",
                        AMFVariantStruct::from_int64(AMF_VIDEO_ENCODER_QUALITY_PRESET_SPEED),
                    );
                    let _ = set_component_prop(
                        comp,
                        "LowLatencyInternal",
                        AMFVariantStruct::from_bool(true),
                    );
                    let _ = set_component_prop(
                        comp,
                        "MaxNumRefFrames",
                        AMFVariantStruct::from_int64(1),
                    );
                    let _ = set_component_prop(
                        comp,
                        "BPicturesPattern",
                        AMFVariantStruct::from_int64(0),
                    );
                    let _ = set_component_prop(
                        comp,
                        "RateControlMethod",
                        AMFVariantStruct::from_int64(AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_CBR),
                    );
                    let _ = set_component_prop(
                        comp,
                        "FrameSize",
                        AMFVariantStruct::from_size(width as i32, height as i32),
                    );
                    let _ = set_component_prop(
                        comp,
                        "FrameRate",
                        AMFVariantStruct::from_rate(fps, 1),
                    );
                    let _ = set_component_prop(
                        comp,
                        "TargetBitrate",
                        AMFVariantStruct::from_int64(bitrate_bps),
                    );
                    let _ = set_component_prop(
                        comp,
                        "PeakBitrate",
                        AMFVariantStruct::from_int64(peak_bps),
                    );
                    let _ = set_component_prop(
                        comp,
                        "IDRPeriod",
                        AMFVariantStruct::from_int64(idr_frames),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HeaderInsertionSpacing",
                        AMFVariantStruct::from_int64(idr_frames),
                    );
                    let _ = set_component_prop(
                        comp,
                        "MinQP_I",
                        AMFVariantStruct::from_int64(min_qp),
                    );
                    let _ = set_component_prop(
                        comp,
                        "MaxQP_I",
                        AMFVariantStruct::from_int64(max_qp),
                    );
                    let _ = set_component_prop(
                        comp,
                        "MinQP_P",
                        AMFVariantStruct::from_int64(min_qp),
                    );
                    let _ = set_component_prop(
                        comp,
                        "MaxQP_P",
                        AMFVariantStruct::from_int64(max_qp),
                    );
                }
                VideoCodecKind::Hevc => {
                    let _ = set_component_prop(
                        comp,
                        "HevcUsage",
                        AMFVariantStruct::from_int64(AMF_VIDEO_ENCODER_USAGE_ULTRA_LOW_LATENCY),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcQualityPreset",
                        AMFVariantStruct::from_int64(AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET_SPEED),
                    );
                    let _ = set_component_prop(
                        comp,
                        "LowLatencyInternal",
                        AMFVariantStruct::from_bool(true),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcMaxNumRefFrames",
                        AMFVariantStruct::from_int64(1),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcRateControlMethod",
                        AMFVariantStruct::from_int64(AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_CBR),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcFrameSize",
                        AMFVariantStruct::from_size(width as i32, height as i32),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcFrameRate",
                        AMFVariantStruct::from_rate(fps, 1),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcTargetBitrate",
                        AMFVariantStruct::from_int64(bitrate_bps),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcPeakBitrate",
                        AMFVariantStruct::from_int64(peak_bps),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcGOPSPerIDR",
                        AMFVariantStruct::from_int64(1),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcGOPSize",
                        AMFVariantStruct::from_int64(idr_frames),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcHeaderInsertionMode",
                        AMFVariantStruct::from_int64(
                            AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE_IDR_ALIGNED,
                        ),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcMinQP_I",
                        AMFVariantStruct::from_int64(min_qp),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcMaxQP_I",
                        AMFVariantStruct::from_int64(max_qp),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcMinQP_P",
                        AMFVariantStruct::from_int64(min_qp),
                    );
                    let _ = set_component_prop(
                        comp,
                        "HevcMaxQP_P",
                        AMFVariantStruct::from_int64(max_qp),
                    );
                }
                VideoCodecKind::Av1 => {}
            }
        }
    }

    fn apply_hot_rate_and_qp(
        sess: &mut AmfSession,
        bitrate_kbps: u32,
        min_qp: Option<(u32, u32)>,
        fps: Option<u32>,
    ) -> bool {
        let comp = sess.component.0;
        let bitrate_bps = i64::from(bitrate_kbps.clamp(400, 100_000)) * 1000;
        let peak_bps = ((bitrate_bps * 5) / 4).min(120_000_000);
        unsafe {
            let (target_k, peak_k, fps_k, min_i_k, max_i_k, min_p_k, max_p_k) = match sess.codec {
                VideoCodecKind::H264 => (
                    "TargetBitrate",
                    "PeakBitrate",
                    "FrameRate",
                    "MinQP_I",
                    "MaxQP_I",
                    "MinQP_P",
                    "MaxQP_P",
                ),
                VideoCodecKind::Hevc => (
                    "HevcTargetBitrate",
                    "HevcPeakBitrate",
                    "HevcFrameRate",
                    "HevcMinQP_I",
                    "HevcMaxQP_I",
                    "HevcMinQP_P",
                    "HevcMaxQP_P",
                ),
                VideoCodecKind::Av1 => return false,
            };

            let r1 = set_component_prop(comp, target_k, AMFVariantStruct::from_int64(bitrate_bps));
            let _ = set_component_prop(comp, peak_k, AMFVariantStruct::from_int64(peak_bps));
            if let Some(new_fps) = fps {
                let clamped_fps = new_fps.clamp(5, 144);
                let _ = set_component_prop(
                    comp,
                    fps_k,
                    AMFVariantStruct::from_rate(clamped_fps, 1),
                );
                sess.fps = clamped_fps;
            }
            if let Some((min_q, max_q)) = min_qp {
                let lo = i64::from(min_q.clamp(0, 51));
                let hi = i64::from(max_q.clamp(lo as u32, 51));
                let _ = set_component_prop(comp, min_i_k, AMFVariantStruct::from_int64(lo));
                let _ = set_component_prop(comp, max_i_k, AMFVariantStruct::from_int64(hi));
                let _ = set_component_prop(comp, min_p_k, AMFVariantStruct::from_int64(lo));
                let _ = set_component_prop(comp, max_p_k, AMFVariantStruct::from_int64(hi));
            }
            if r1 == AMF_OK {
                sess.bitrate_kbps = bitrate_kbps.clamp(400, 100_000);
                true
            } else {
                false
            }
        }
    }

    fn encode_d3d11_native(
        device: &ID3D11Device,
        sess: &mut AmfSession,
        nv12_tex: &ID3D11Texture2D,
        force_idr: bool,
        output_budget: Duration,
        fault: TestFaultInjection,
        is_first_frame: bool,
    ) -> Result<Vec<EncodedPacket>> {
        let started = Instant::now();
        if fault.force_error {
            bail!("injected AMD AMF driver error");
        }
        if !fault.artificial_delay.is_zero() {
            std::thread::sleep(fault.artificial_delay);
            if is_first_frame && started.elapsed() > output_budget {
                bail!(
                    "AMD AMF first-frame encoding exceeded {} ms budget (elapsed={:.2} ms)",
                    output_budget.as_millis(),
                    started.elapsed().as_secs_f64() * 1000.0
                );
            }
        }

        let mut raw_surf: *mut AMFSurface = null_mut();
        let surf_res = unsafe {
            ((*(*sess.context.0).pVtbl).CreateSurfaceFromDX11Native)(
                sess.context.0,
                nv12_tex.as_raw(),
                &mut raw_surf,
                null_mut(),
            )
        };
        if surf_res != AMF_OK || raw_surf.is_null() {
            if let Some(reason) = crate::device_removed_reason(device) {
                if crate::is_dxgi_device_lost_hr(reason) {
                    return Err(anyhow!(crate::GpuDeviceLostError {
                        stage: "amf_create_surface",
                        hr: reason,
                        removed_reason: Some(reason),
                    }));
                }
            }
            bail!("AMFContext::CreateSurfaceFromDX11Native failed: AMF_RESULT={surf_res}");
        }
        let surf_guard = AmfSurfaceGuard(raw_surf);

        let pts = sess.frame_pts_index * (10_000_000 / i64::from(sess.fps.max(1)));
        sess.frame_pts_index += 1;
        let need_idr = force_idr || sess.force_next_idr;
        sess.force_next_idr = false;
        unsafe {
            ((*(*surf_guard.0).pVtbl).base.SetPts)(surf_guard.0 as *mut AMFData, pts);
            if need_idr {
                let key = match sess.codec {
                    VideoCodecKind::H264 => "ForcePictureType",
                    VideoCodecKind::Hevc => "HevcForcePictureType",
                    VideoCodecKind::Av1 => "ForcePictureType",
                };
                let _ = set_surface_prop(
                    surf_guard.0,
                    key,
                    AMFVariantStruct::from_int64(AMF_VIDEO_ENCODER_PICTURE_TYPE_IDR),
                );
            }
        }

        let mut packets = Vec::new();
        let mut submitted = false;
        for _ in 0..8 {
            let sub_res = unsafe {
                ((*(*sess.component.0).pVtbl).SubmitInput)(
                    sess.component.0,
                    surf_guard.0 as *mut AMFData,
                )
            };
            if sub_res == AMF_OK {
                submitted = true;
                break;
            } else if sub_res == AMF_INPUT_FULL {
                if let Some(pkt) = Self::try_pull_packet(device, sess)? {
                    packets.push(pkt);
                } else {
                    std::thread::yield_now();
                }
            } else {
                if let Some(reason) = crate::device_removed_reason(device) {
                    if crate::is_dxgi_device_lost_hr(reason) {
                        return Err(anyhow!(crate::GpuDeviceLostError {
                            stage: "amf_submit_input",
                            hr: reason,
                            removed_reason: Some(reason),
                        }));
                    }
                }
                bail!("AMFComponent::SubmitInput failed: AMF_RESULT={sub_res}");
            }
            if is_first_frame && started.elapsed() > output_budget {
                bail!("AMD AMF SubmitInput exceeded first-frame timeout budget");
            }
        }
        ensure!(submitted, "AMD AMF SubmitInput stayed AMF_INPUT_FULL");

        loop {
            match Self::try_pull_packet(device, sess)? {
                Some(pkt) => {
                    packets.push(pkt);
                    // 低延迟 P/IDR 单包产出后即刻返回
                    if is_first_frame && started.elapsed() > output_budget {
                        bail!(
                            "AMD AMF first frame exceeded {} ms budget (elapsed={:.2} ms)",
                            output_budget.as_millis(),
                            started.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                    break;
                }
                None => {
                    if started.elapsed() > output_budget {
                        if is_first_frame {
                            bail!(
                                "AMD AMF first-frame QueryOutput timed out after {:.2} ms (> {} ms)",
                                started.elapsed().as_secs_f64() * 1000.0,
                                output_budget.as_millis()
                            );
                        }
                        break;
                    }
                    if started.elapsed() < Duration::from_micros(600) {
                        std::thread::yield_now();
                    } else {
                        std::thread::sleep(Duration::from_micros(200));
                    }
                }
            }
        }

        if is_first_frame && packets.is_empty() {
            bail!("AMD AMF first frame returned zero encoded packets within budget");
        }
        Ok(packets)
    }

    fn try_pull_packet(device: &ID3D11Device, sess: &mut AmfSession) -> Result<Option<EncodedPacket>> {
        let mut raw_data: *mut AMFData = null_mut();
        let q_res = unsafe {
            ((*(*sess.component.0).pVtbl).QueryOutput)(sess.component.0, &mut raw_data)
        };
        if q_res == AMF_REPEAT || (q_res == AMF_OK && raw_data.is_null()) {
            return Ok(None);
        }
        if q_res != AMF_OK {
            if let Some(reason) = crate::device_removed_reason(device) {
                if crate::is_dxgi_device_lost_hr(reason) {
                    return Err(anyhow!(crate::GpuDeviceLostError {
                        stage: "amf_query_output",
                        hr: reason,
                        removed_reason: Some(reason),
                    }));
                }
            }
            bail!("AMFComponent::QueryOutput failed: AMF_RESULT={q_res}");
        }
        let data_guard = AmfDataGuard(raw_data);
        let mut raw_buf: *mut AMFBuffer = null_mut();
        let qi_res = unsafe {
            ((*(*data_guard.0).pVtbl).QueryInterface)(
                data_guard.0,
                &IID_AMF_BUFFER,
                (&mut raw_buf as *mut *mut AMFBuffer).cast::<*mut c_void>(),
            )
        };
        if qi_res != AMF_OK || raw_buf.is_null() {
            bail!("AMFData::QueryInterface(IID_AMFBuffer) failed: AMF_RESULT={qi_res}");
        }
        let buf_guard = AmfBufferGuard(raw_buf);

        let size = unsafe { ((*(*buf_guard.0).pVtbl).GetSize)(buf_guard.0) };
        let ptr = unsafe { ((*(*buf_guard.0).pVtbl).GetNative)(buf_guard.0) };
        if size == 0 || ptr.is_null() {
            return Ok(None);
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, size).to_vec() };
        let raw_kf = sess.codec.is_keyframe(&bytes);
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
        Ok(Some(EncodedPacket {
            data,
            keyframe,
            encode_timestamp: 0,
        }))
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

    /// 同步释放全部 AMF 原生句柄并基于同设备懒初始化 `MfDualSlotEncoder` 回落槽。
    fn activate_lazy_fallback(&mut self, reason: &str) -> Result<()> {
        if self.fallen_back {
            return Ok(());
        }
        tracing::warn!(
            encoder = %self.amf_name,
            reason,
            "AMD AMF triggering 0-drop-frame lazy fallback to MfDualSlotEncoder"
        );
        // 1. 立即释放所有 AMF 原生句柄（Component -> Context）
        if let Ok(mut guard) = self.session.lock() {
            *guard = None;
        }
        self.test_fault = TestFaultInjection::default();

        // 2. 在同设备懒初始化 MfDualSlotEncoder
        let (mf_dual, _applied_fps) = open_mf_dual_slot_fallback(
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
        self.fallback_reason = Some(reason.to_string());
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
        let can_zero_copy = self.active_zero_copy;
        if !can_zero_copy {
            let nv12 = self.readback_nv12_from_d3d11(nv12_tex)?;
            let mut fb = self
                .fallback
                .lock()
                .map_err(|_| anyhow!("AMF fallback mutex poisoned"))?;
            let enc = fb
                .as_mut()
                .ok_or_else(|| anyhow!("AMF fallback encoder missing"))?;
            return enc.encode_nv12_buffer(&nv12, force_idr);
        }
        let mut fb = self
            .fallback
            .lock()
            .map_err(|_| anyhow!("AMF fallback mutex poisoned"))?;
        let enc = fb
            .as_mut()
            .ok_or_else(|| anyhow!("AMF fallback encoder missing"))?;
        enc.encode_d3d11_texture(nv12_tex, force_idr)
    }
}

impl VideoEncoder for AmfEncoder {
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
                return Self::apply_hot_rate_and_qp(sess, bitrate_kbps, None, None);
            }
        }
        false
    }

    fn set_rate_and_qp(
        &self,
        bitrate_kbps: u32,
        min_qp: u32,
        max_qp: u32,
        fps: u32,
        _tight_vbv: bool,
    ) -> bool {
        if self.fallen_back {
            if let Ok(fb) = self.fallback.lock() {
                if let Some(enc) = fb.as_ref() {
                    return enc.set_rate_and_qp(bitrate_kbps, min_qp, max_qp, fps, _tight_vbv);
                }
            }
            return false;
        }
        if let Ok(mut guard) = self.session.lock() {
            if let Some(sess) = guard.as_mut() {
                return Self::apply_hot_rate_and_qp(
                    sess,
                    bitrate_kbps,
                    Some((min_qp, max_qp)),
                    Some(fps),
                );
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
        let mut reinit_ok = false;
        if let Ok(mut guard) = self.session.lock() {
            if let Some(sess) = guard.as_mut() {
                unsafe {
                    let _ = ((*(*sess.component.0).pVtbl).Terminate)(sess.component.0);
                    Self::configure_component_properties(
                        sess.component.0,
                        sess.codec,
                        w,
                        h,
                        sess.fps,
                        bitrate_kbps,
                        min_qp,
                        max_qp,
                    );
                    let r = ((*(*sess.component.0).pVtbl).Init)(
                        sess.component.0,
                        AMF_SURFACE_NV12,
                        w as i32,
                        h as i32,
                    );
                    if r == AMF_OK {
                        sess.width = w;
                        sess.height = h;
                        sess.bitrate_kbps = bitrate_kbps.clamp(400, 100_000);
                        sess.force_next_idr = true;
                        sess.cached_vps = None;
                        sess.cached_sps = None;
                        sess.cached_pps = None;
                        reinit_ok = true;
                    }
                }
            }
        }
        if reinit_ok {
            self.opts.width = w;
            self.opts.height = h;
            self.opts.bitrate_kbps = bitrate_kbps.clamp(400, 100_000);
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
            Duration::from_millis(AMF_STEADY_OUTPUT_TIMEOUT_MS)
        };
        let fault = self.test_fault;

        let native_res = {
            let mut guard = self
                .session
                .lock()
                .map_err(|_| anyhow!("AMF session mutex poisoned"))?;
            match guard.as_mut() {
                Some(sess) => {
                    Self::encode_d3d11_native(&self.device, sess, nv12_tex, force_idr, budget, fault, is_first)
                }
                None => Err(anyhow!("AMF session unavailable")),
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
                            stage: "amf_encode_d3d11_texture",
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
                .map_err(|_| anyhow!("AMF fallback mutex poisoned"))?;
            let enc = fb
                .as_mut()
                .ok_or_else(|| anyhow!("AMF fallback encoder missing"))?;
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
                .map_err(|_| anyhow!("AMF fallback mutex poisoned"))?;
            let enc = fb
                .as_mut()
                .ok_or_else(|| anyhow!("AMF fallback encoder missing"))?;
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
    fn amf_c_abi_layout_and_vtables_match_spec() {
        assert_eq!(size_of::<AMFGuid>(), 16);
        assert_eq!(size_of::<AMFRect>(), 16);
        assert_eq!(size_of::<AMFSize>(), 8);
        assert_eq!(size_of::<AMFRate>(), 8);
        assert_eq!(size_of::<AMFVariantUnion>(), 16);
        assert_eq!(size_of::<AMFVariantStruct>(), 24);
        assert_eq!(offset_of!(AMFVariantStruct, var_type), 0);
        assert_eq!(offset_of!(AMFVariantStruct, payload), 8);

        let ptr_sz = size_of::<*const c_void>();
        assert_eq!(offset_of!(AMFFactoryVtbl, CreateContext), 0);
        assert_eq!(offset_of!(AMFFactoryVtbl, CreateComponent), ptr_sz);
        assert_eq!(offset_of!(AMFContextVtbl, Terminate), 13 * ptr_sz);
        assert_eq!(offset_of!(AMFContextVtbl, InitDX11), 18 * ptr_sz);
        assert_eq!(
            offset_of!(AMFContextVtbl, CreateSurfaceFromDX11Native),
            49 * ptr_sz
        );
        assert_eq!(offset_of!(AMFComponentVtbl, SetProperty), 3 * ptr_sz);
        assert_eq!(offset_of!(AMFComponentVtbl, Init), 17 * ptr_sz);
        assert_eq!(offset_of!(AMFComponentVtbl, SubmitInput), 22 * ptr_sz);
        assert_eq!(offset_of!(AMFComponentVtbl, QueryOutput), 23 * ptr_sz);
        assert_eq!(offset_of!(AMFBufferVtbl, GetSize), 24 * ptr_sz);
        assert_eq!(offset_of!(AMFBufferVtbl, GetNative), 25 * ptr_sz);
        assert_eq!(offset_of!(AMFSurfaceVtbl, GetFormat), 23 * ptr_sz);
    }

    #[test]
    fn amf_tdr_device_lost_error_is_typed_and_recoverable() {
        let err = anyhow!(crate::GpuDeviceLostError {
            stage: "amf_submit_input",
            hr: crate::DXGI_ERROR_DEVICE_RESET_HR,
            removed_reason: Some(crate::DXGI_ERROR_DEVICE_RESET_HR),
        });
        assert!(err.downcast_ref::<crate::GpuDeviceLostError>().is_some());
        assert!(err.to_string().contains("DXGI_ERROR_DEVICE_RESET"));
    }
}
