#pragma once

// Shared C-ABI IOCTL contract between `QlinkSuperDisplay.dll` (UMDF 2.0 IddCx)
// and `crates/qlink-vdd/src/protocol.rs`.
// Keep field layout and IOCTL codes byte-for-byte identical.

#include <stdint.h>
#include <initguid.h>

#ifdef _WIN32
#include <winioctl.h>
#endif

// {7A94E3B1-5C42-4D88-9F1A-2B6E8C3D4A01}
DEFINE_GUID(
    GUID_DEVINTERFACE_QLINK_VDD,
    0x7a94e3b1, 0x5c42, 0x4d88,
    0x9f, 0x1a, 0x2b, 0x6e, 0x8c, 0x3d, 0x4a, 0x01
);

#define QLINK_VDD_DOS_DEVICE_NAME   L"\\DosDevices\\QlinkSuperDisplay"
#define QLINK_VDD_USER_DEVICE_PATH  L"\\\\.\\QlinkSuperDisplay"

#define QLINK_VDD_ABI_VERSION       1u
#define QLINK_VDD_MAX_MONITORS      4u
#define QLINK_VDD_SLOT_ALL          0xFFFFFFFFu

#define FILE_DEVICE_QLINK_VDD       0x8000u

#define IOCTL_QLINK_VDD_QUERY_INFO \
    CTL_CODE(FILE_DEVICE_QLINK_VDD, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS)

#define IOCTL_QLINK_VDD_ADD_MONITOR \
    CTL_CODE(FILE_DEVICE_QLINK_VDD, 0x801, METHOD_BUFFERED, FILE_READ_ACCESS | FILE_WRITE_ACCESS)

#define IOCTL_QLINK_VDD_REMOVE_MONITOR \
    CTL_CODE(FILE_DEVICE_QLINK_VDD, 0x802, METHOD_BUFFERED, FILE_READ_ACCESS | FILE_WRITE_ACCESS)

#define IOCTL_QLINK_VDD_UPDATE_MODE \
    CTL_CODE(FILE_DEVICE_QLINK_VDD, 0x803, METHOD_BUFFERED, FILE_READ_ACCESS | FILE_WRITE_ACCESS)

#define IOCTL_QLINK_VDD_HEARTBEAT \
    CTL_CODE(FILE_DEVICE_QLINK_VDD, 0x804, METHOD_BUFFERED, FILE_ANY_ACCESS)

// 纯增量 IOCTL 0x805：查询最近一帧 DirtyRects 外接矩形与静态帧/HDR10 状态快照（100% 兼容旧版 0x800..0x804）
#define IOCTL_QLINK_VDD_GET_DIRTY_RECTS \
    CTL_CODE(FILE_DEVICE_QLINK_VDD, 0x805, METHOD_BUFFERED, FILE_ANY_ACCESS)

#define QLINK_VDD_DIRTY_FLAG_HAS_RECTS     (1u << 0)
#define QLINK_VDD_DIRTY_FLAG_STATIC_FRAME  (1u << 1)
#define QLINK_VDD_DIRTY_FLAG_POINTER_ONLY  (1u << 2)
#define QLINK_VDD_DIRTY_FLAG_HDR10_ACTIVE  (1u << 3)

#pragma pack(push, 4)

typedef struct _QLINK_VDD_DRIVER_INFO {
    uint32_t abi_version;
    uint32_t max_monitors;
    uint32_t active_monitors;
    uint32_t supports_hdr10;
    uint32_t supports_render_luid;
    uint32_t driver_build;
} QLINK_VDD_DRIVER_INFO;

typedef struct _QLINK_VDD_ADD_MONITOR_IN {
    uint32_t abi_version;
    uint32_t width;
    uint32_t height;
    uint32_t refresh_hz;
    uint32_t hdr10;
    uint32_t render_luid_low;
    int32_t  render_luid_high;
    uint32_t flags;
} QLINK_VDD_ADD_MONITOR_IN;

typedef struct _QLINK_VDD_ADD_MONITOR_OUT {
    uint32_t slot_id;
    uint32_t edid_serial;
    uint32_t bound_luid_low;
    int32_t  bound_luid_high;
} QLINK_VDD_ADD_MONITOR_OUT;

typedef struct _QLINK_VDD_REMOVE_MONITOR_IN {
    uint32_t abi_version;
    uint32_t slot_id;
} QLINK_VDD_REMOVE_MONITOR_IN;

typedef struct _QLINK_VDD_UPDATE_MODE_IN {
    uint32_t abi_version;
    uint32_t slot_id;
    uint32_t width;
    uint32_t height;
    uint32_t refresh_hz;
    uint32_t hdr10;
} QLINK_VDD_UPDATE_MODE_IN;

typedef struct _QLINK_VDD_DIRTY_RECTS_IN {
    uint32_t abi_version;
    uint32_t slot_id;
} QLINK_VDD_DIRTY_RECTS_IN; // 8 字节

typedef struct _QLINK_VDD_DIRTY_RECTS_OUT {
    uint32_t abi_version;
    uint32_t slot_id;
    uint64_t frame_seq;
    uint32_t dirty_count;
    uint32_t flags;
    int32_t  bbox_left;
    int32_t  bbox_top;
    int32_t  bbox_right;
    int32_t  bbox_bottom;
    uint32_t dirty_area_px;
    uint32_t frame_width;
    uint32_t frame_height;
} QLINK_VDD_DIRTY_RECTS_OUT; // 52 字节（#pragma pack(4)：11 个 32 位字段 + 1 个 64 位字段）

#pragma pack(pop)
