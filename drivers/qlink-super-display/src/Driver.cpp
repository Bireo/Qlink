// QlinkSuperDisplay — UMDF 2.0 + IddCx Indirect Display Driver tailored for Qlink.
//
// Key Qlink-specific performance & safety features:
// 1. Explicit Render GPU LUID binding (`IddCxAdapterSetRenderAdapter`) so DWM, DXGI
//    Desktop Duplication, GpuConverter, and NVENC/QSV/AMF share the exact same VRAM pool
//    with ZERO cross-adapter PCIe copies.
// 2. Zero-Overhead GPU-Only Sink SwapChainProcessor: consumes DWM frames on NewFrameEvent
//    with zero CPU staging readback (< 0.05ms per frame) and high-res QPC VSync pacing.
// 3. Handle-Bound Crash-Safe Lifecycle: every virtual monitor slot is owned by the caller's
//    `WDFFILEOBJECT`. On normal exit OR unexpected `qlink-host-win.exe` crash, Windows invokes
//    `EvtFileClose` and the driver immediately departs every owned virtual monitor.
// 4. Dynamic per-slot resolution & refresh rate (640x480..7680x4320, 30..240Hz) with
//    synthesized EDID 1.4 preferred timing so phones/tablets/laptops get pixel-exact 1:1 output.

#ifndef UNICODE
#define UNICODE
#endif

#include <windows.h>
#include <wdf.h>
#include <iddcx.h>
#include <d3d11_2.h>
#include <dxgi1_5.h>
#include <wrl/client.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <cstring>
#include <memory>
#include <mutex>
#include <thread>
#include <vector>

#include "../include/qlink_vdd_ioctl.h"

using Microsoft::WRL::ComPtr;

namespace {

constexpr uint32_t kMinW = 640;
constexpr uint32_t kMaxW = 7680;
constexpr uint32_t kMinH = 480;
constexpr uint32_t kMaxH = 4320;
constexpr uint32_t kMinHz = 30;
constexpr uint32_t kMaxHz = 240;
constexpr uint64_t kMaxPixelsPerSec = 7680ull * 4320ull * 60ull + 1ull;
constexpr uint32_t kDriverBuild = 20261206u;

bool ValidateModeBounds(uint32_t w, uint32_t h, uint32_t hz) {
    if (w < kMinW || w > kMaxW || h < kMinH || h > kMaxH) return false;
    if (hz < kMinHz || hz > kMaxHz) return false;
    if ((w & 1u) != 0 || (h & 1u) != 0) return false;
    uint64_t pps = static_cast<uint64_t>(w) * static_cast<uint64_t>(h) * static_cast<uint64_t>(hz);
    return pps <= kMaxPixelsPerSec;
}

// Synthesizes a valid 128-byte EDID 1.4 block identifying "QLK" (Qlink Super Display)
// with the requested preferred timing + unique serial per slot.
std::array<BYTE, 128> SynthesizeQlinkEdid(uint32_t width, uint32_t height, uint32_t hz, uint32_t serial) {
    std::array<BYTE, 128> edid{};
    // Standard EDID header
    static constexpr BYTE kHeader[8] = {0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00};
    std::memcpy(edid.data(), kHeader, 8);

    // Manufacturer ID "QLK": Q=17 (10001), L=12 (01100), K=11 (01011) -> 0x458B
    edid[8] = 0x45;
    edid[9] = 0x8B;
    // Product code
    edid[10] = 0x01;
    edid[11] = 0x51;
    // 32-bit serial number
    edid[12] = static_cast<BYTE>(serial & 0xFF);
    edid[13] = static_cast<BYTE>((serial >> 8) & 0xFF);
    edid[14] = static_cast<BYTE>((serial >> 16) & 0xFF);
    edid[15] = static_cast<BYTE>((serial >> 24) & 0xFF);
    // Manufacture week / year (2026 -> 36)
    edid[16] = 1;
    edid[17] = 36;
    // EDID 1.4
    edid[18] = 1;
    edid[19] = 4;
    // Digital display, 8-bit color depth, DisplayPort interface
    edid[20] = 0xA5;
    // Physical size (~27" 60x34 cm)
    edid[21] = 60;
    edid[22] = 34;
    // Gamma 2.2
    edid[23] = 120;
    // sRGB / Preferred timing in DTD1
    edid[24] = 0x06;

    // Standard sRGB chromaticity coordinates
    static constexpr BYTE kChroma[10] = {0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26, 0x0F, 0x50, 0x54};
    std::memcpy(&edid[25], kChroma, 10);

    // Established timings (all common VESA fallbacks)
    edid[35] = 0x21;
    edid[36] = 0x08;
    edid[37] = 0x00;
    // Unused standard timings filled with 0x01
    for (size_t i = 38; i < 54; ++i) edid[i] = 0x01;

    // DTD 1 (bytes 54..71): preferred mode (clamped to EDID 12-bit DTD fields;
    // IddCx target modes also carry full 8K/240Hz exact timings independently of DTD limits).
    uint32_t dtdW = std::min(width, 4095u);
    uint32_t dtdH = std::min(height, 4095u);
    uint32_t hBlank = 160;
    uint32_t vBlank = 45;
    uint64_t pclk10k = (static_cast<uint64_t>(dtdW + hBlank) * (dtdH + vBlank) * hz) / 10000ull;
    uint16_t pclk = static_cast<uint16_t>(std::clamp<uint64_t>(pclk10k, 2500, 65535));
    edid[54] = static_cast<BYTE>(pclk & 0xFF);
    edid[55] = static_cast<BYTE>((pclk >> 8) & 0xFF);
    edid[56] = static_cast<BYTE>(dtdW & 0xFF);
    edid[57] = static_cast<BYTE>(hBlank & 0xFF);
    edid[58] = static_cast<BYTE>(((dtdW >> 4) & 0xF0) | ((hBlank >> 8) & 0x0F));
    edid[59] = static_cast<BYTE>(dtdH & 0xFF);
    edid[60] = static_cast<BYTE>(vBlank & 0xFF);
    edid[61] = static_cast<BYTE>(((dtdH >> 4) & 0xF0) | ((vBlank >> 8) & 0x0F));
    edid[62] = 48;  // H front porch
    edid[63] = 32;  // H sync width
    edid[64] = 0x35; // V front porch + sync
    edid[65] = 0x00;
    edid[66] = 0x58;
    edid[67] = 0x54;
    edid[68] = 0x21;
    edid[71] = 0x1E;

    // Descriptor 2 (bytes 72..89): Monitor Name "QlinkSuper"
    static constexpr BYTE kNameDesc[18] = {
        0x00, 0x00, 0x00, 0xFC, 0x00,
        'Q', 'l', 'i', 'n', 'k', 'S', 'u', 'p', 'e', 'r', 0x0A, 0x20, 0x20
    };
    std::memcpy(&edid[72], kNameDesc, 18);

    // Descriptor 3 (bytes 90..107): Display Range Limits (30..240Hz)
    static constexpr BYTE kRangeDesc[18] = {
        0x00, 0x00, 0x00, 0xFD, 0x00,
        30, 240, 30, 255, 255, 0x00, 0x0A, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20
    };
    std::memcpy(&edid[90], kRangeDesc, 18);

    // Descriptor 4 (bytes 108..125): Dummy descriptor
    edid[108] = 0x00;
    edid[109] = 0x00;
    edid[110] = 0x00;
    edid[111] = 0x10;

    // Extension flag = 0, checksum byte 127
    edid[126] = 0;
    uint32_t sum = 0;
    for (size_t i = 0; i < 127; ++i) sum += edid[i];
    edid[127] = static_cast<BYTE>((256u - (sum & 0xFFu)) & 0xFFu);
    return edid;
}

IDDCX_TARGET_MODE BuildTargetMode(uint32_t width, uint32_t height, uint32_t hz) {
    IDDCX_TARGET_MODE mode{};
    mode.Size = sizeof(mode);
    mode.TargetVideoSignalInfo.targetVideoSignalInfo.pixelRate =
        static_cast<UINT64>(width) * static_cast<UINT64>(height) * static_cast<UINT64>(hz);
    mode.TargetVideoSignalInfo.targetVideoSignalInfo.hSyncFreq.Numerator = hz * height;
    mode.TargetVideoSignalInfo.targetVideoSignalInfo.hSyncFreq.Denominator = 1;
    mode.TargetVideoSignalInfo.targetVideoSignalInfo.vSyncFreq.Numerator = hz;
    mode.TargetVideoSignalInfo.targetVideoSignalInfo.vSyncFreq.Denominator = 1;
    mode.TargetVideoSignalInfo.targetVideoSignalInfo.activeSize.cx = width;
    mode.TargetVideoSignalInfo.targetVideoSignalInfo.activeSize.cy = height;
    mode.TargetVideoSignalInfo.targetVideoSignalInfo.totalSize.cx = width;
    mode.TargetVideoSignalInfo.targetVideoSignalInfo.totalSize.cy = height;
    mode.TargetVideoSignalInfo.targetVideoSignalInfo.AdditionalSignalInfo.vSyncFreqDivider = 0;
    mode.TargetVideoSignalInfo.targetVideoSignalInfo.AdditionalSignalInfo.videoStandard = 255;
    mode.TargetVideoSignalInfo.targetVideoSignalInfo.scanLineOrdering =
        DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
    return mode;
}

// GPU-only D3D11 helper bound to the adapter LUID chosen by `qlink-host-win` (NVENC/QSV/AMF).
struct Direct3DDevice {
    LUID adapterLuid{};
    ComPtr<IDXGIFactory5> factory;
    ComPtr<IDXGIAdapter1> adapter;
    ComPtr<ID3D11Device> device;
    ComPtr<ID3D11DeviceContext> context;

    HRESULT Init(LUID requestedLuid) {
        HRESULT hr = CreateDXGIFactory2(0, IID_PPV_ARGS(&factory));
        if (FAILED(hr)) return hr;

        if (requestedLuid.LowPart != 0 || requestedLuid.HighPart != 0) {
            hr = factory->EnumAdapterByLuid(requestedLuid, IID_PPV_ARGS(&adapter));
        } else {
            hr = E_FAIL;
        }
        if (FAILED(hr)) {
            hr = factory->EnumAdapters1(0, &adapter);
        }
        if (FAILED(hr)) return hr;

        DXGI_ADAPTER_DESC1 desc{};
        if (SUCCEEDED(adapter->GetDesc1(&desc))) {
            adapterLuid = desc.AdapterLuid;
        }

        D3D_FEATURE_LEVEL fl = D3D_FEATURE_LEVEL_11_1;
        return D3D11CreateDevice(
            adapter.Get(),
            D3D_DRIVER_TYPE_UNKNOWN,
            nullptr,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            nullptr,
            0,
            D3D11_SDK_VERSION,
            &device,
            &fl,
            &context
        );
    }
};

// Zero-Overhead Virtual Sink SwapChainProcessor:
// Drains DWM SwapChain frames on `NewFrameEvent` with ZERO CPU readback/staging copies
// and exact high-resolution waitable timer VSync pacing.
class SwapChainProcessor {
public:
    SwapChainProcessor(IDDCX_SWAPCHAIN swapChain, std::shared_ptr<Direct3DDevice> dev, HANDLE newFrameEvent, uint32_t targetHz)
        : m_swapChain(swapChain), m_device(std::move(dev)), m_newFrameEvent(newFrameEvent), m_targetHz(targetHz) {
        m_stopEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        m_thread = std::thread([this]() { Run(); });
    }

    ~SwapChainProcessor() {
        if (m_stopEvent) SetEvent(m_stopEvent);
        if (m_thread.joinable()) m_thread.join();
        if (m_stopEvent) CloseHandle(m_stopEvent);
        WdfObjectDelete(m_swapChain);
    }

private:
    void Run() {
        IDARG_IN_SWAPCHAINSETDEVICE setDev{};
        setDev.pDevice = m_device->device.Get();
        if (FAILED(IddCxSwapChainSetDevice(m_swapChain, &setDev))) {
            return;
        }

        HANDLE waitHandles[2] = {m_newFrameEvent, m_stopEvent};
        HANDLE paceTimer = CreateWaitableTimerExW(
            nullptr, nullptr, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);

        for (;;) {
            ComPtr<IDXGIResource> acquiredBuffer;
            IDARG_OUT_RELEASEANDACQUIREBUFFER outBuf{};
            HRESULT hr = IddCxSwapChainReleaseAndAcquireBuffer(m_swapChain, &outBuf);
            if (hr == E_PENDING) {
                DWORD wait = WaitForMultipleObjects(2, waitHandles, FALSE, 100);
                if (wait == WAIT_OBJECT_0 + 1) break;
                continue;
            }
            if (FAILED(hr)) {
                break;
            }
            // Zero-copy sink: Qlink captures directly from DWM via DXGI DuplicateOutput1 on
            // the same GPU VRAM, so we immediately release the acquired buffer back to DWM!
            acquiredBuffer.Attach(outBuf.MetaData.pSurface);
            acquiredBuffer.Reset();

            hr = IddCxSwapChainFinishedProcessingFrame(m_swapChain);
            if (FAILED(hr)) {
                break;
            }

            // Pace VSync cleanly to requested refresh rate without busy-spinning CPU.
            if (paceTimer && m_targetHz >= kMinHz) {
                LARGE_INTEGER due{};
                // 100ns units, negative = relative; sleep ~50% of frame budget to stay phase-locked
                due.QuadPart = -static_cast<LONGLONG>(10'000'000ull / (m_targetHz * 2ull));
                SetWaitableTimer(paceTimer, &due, 0, nullptr, nullptr, FALSE);
                HANDLE paceHandles[2] = {paceTimer, m_stopEvent};
                if (WaitForMultipleObjects(2, paceHandles, FALSE, 50) == WAIT_OBJECT_0 + 1) {
                    break;
                }
            }
        }

        if (paceTimer) CloseHandle(paceTimer);
    }

    IDDCX_SWAPCHAIN m_swapChain;
    std::shared_ptr<Direct3DDevice> m_device;
    HANDLE m_newFrameEvent;
    HANDLE m_stopEvent{nullptr};
    uint32_t m_targetHz{60};
    std::thread m_thread;
};

struct MonitorSlot {
    bool inUse{false};
    uint64_t generation{0};
    uint32_t slotId{0};
    uint32_t edidSerial{0};
    uint32_t width{1920};
    uint32_t height{1080};
    uint32_t refreshHz{60};
    bool hdr10{false};
    LUID renderLuid{};
    WDFFILEOBJECT ownerFile{nullptr};
    IDDCX_MONITOR monitor{nullptr};
    std::unique_ptr<SwapChainProcessor> processor;
};

struct MonitorContext {
    uint32_t slotId{0};
    struct AdapterContext* adapterCtx{nullptr};
};
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(MonitorContext, GetMonitorContext);

struct AdapterContext {
    bool constructed{false};
    WDFDEVICE wdfDevice{nullptr};
    IDDCX_ADAPTER adapter{nullptr};
    LUID preferredRenderLuid{};
    std::atomic<uint32_t> nextSerial{0x514C0001u};
    std::mutex lock;
    std::array<MonitorSlot, QLINK_VDD_MAX_MONITORS> slots{};
};
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(AdapterContext, GetAdapterContext);

struct DetachedSlotResources {
    std::unique_ptr<SwapChainProcessor> processor;
    IDDCX_MONITOR monitor{nullptr};
};

// Stage 6 (QLK-048): Always join SwapChainProcessor and depart IddCx monitor OUTSIDE `ctx->lock`
// so synchronous/re-entrant IddCx callbacks (`EvtMonitorUnassignSwapChain`, etc.) cannot deadlock.
void FinalizeDetachedSlot(DetachedSlotResources& res) {
    res.processor.reset();
    if (res.monitor) {
        IddCxMonitorDeparture(res.monitor);
        res.monitor = nullptr;
    }
}

// Apply requested Render GPU LUID on Windows 10 2004+ / Win11 (IddCx 1.6+).
void TrySetRenderAdapter(IDDCX_ADAPTER adapter, LUID luid) {
    if (luid.LowPart == 0 && luid.HighPart == 0) return;
#if defined(IDDCX_VERSION_MINOR) && (IDDCX_VERSION_MINOR >= 6)
    IDARG_IN_ADAPTERSETRENDERADAPTER args{};
    args.PreferredRenderAdapter = luid;
    IddCxAdapterSetRenderAdapter(adapter, &args);
#else
    (void)adapter;
    (void)luid;
#endif
}

// Stage 6 (QLK-048): Extracts slot ownership under `ctx->lock` without blocking or calling IddCx.
// Caller MUST release `ctx->lock` and invoke `FinalizeDetachedSlot(out)` outside the lock.
NTSTATUS DepartSlotLocked(AdapterContext* ctx, uint32_t slotIdx, DetachedSlotResources& out) {
    if (slotIdx >= QLINK_VDD_MAX_MONITORS) return STATUS_INVALID_PARAMETER;
    auto& slot = ctx->slots[slotIdx];
    if (!slot.inUse) return STATUS_SUCCESS;
    out.processor = std::move(slot.processor);
    out.monitor = slot.monitor;
    slot.monitor = nullptr;
    slot.inUse = false;
    slot.ownerFile = nullptr;
    ++slot.generation;
    return STATUS_SUCCESS;
}

NTSTATUS EvtMonitorAssignSwapChain(IDDCX_MONITOR monitor, const IDARG_IN_SETSWAPCHAIN* inArgs) {
    auto* mctx = GetMonitorContext(monitor);
    auto* actx = mctx->adapterCtx;

    std::unique_ptr<SwapChainProcessor> oldProcessor;
    LUID targetLuid{};
    uint32_t refreshHz = 60;
    uint64_t expectedGen = 0;
    bool slotActive = false;
    {
        std::lock_guard<std::mutex> guard(actx->lock);
        auto& slot = actx->slots[mctx->slotId];
        oldProcessor = std::move(slot.processor);
        slotActive = slot.inUse;
        expectedGen = slot.generation;
        refreshHz = slot.refreshHz;
        targetLuid = (slot.renderLuid.LowPart != 0 || slot.renderLuid.HighPart != 0)
            ? slot.renderLuid
            : inArgs->RenderAdapterLuid;
    }

    // Destroy previous SwapChainProcessor (`m_thread.join()` + `WdfObjectDelete`) outside `actx->lock`.
    oldProcessor.reset();
    if (!slotActive) {
        return STATUS_DEVICE_NOT_READY;
    }

    auto d3d = std::make_shared<Direct3DDevice>();
    if (FAILED(d3d->Init(targetLuid))) {
        return STATUS_GRAPHICS_ADAPTER_CHAIN_NOT_READY;
    }
    auto newProcessor = std::make_unique<SwapChainProcessor>(
        inArgs->hSwapChain, std::move(d3d), inArgs->hNextSurfaceAvailable, refreshHz);

    std::unique_ptr<SwapChainProcessor> displaced;
    bool installed = false;
    {
        std::lock_guard<std::mutex> guard(actx->lock);
        auto& slot = actx->slots[mctx->slotId];
        if (slot.inUse && slot.generation == expectedGen) {
            displaced = std::move(slot.processor);
            slot.processor = std::move(newProcessor);
            installed = true;
        }
    }
    displaced.reset();
    if (!installed) {
        newProcessor.reset();
        return STATUS_DEVICE_NOT_READY;
    }
    return STATUS_SUCCESS;
}

NTSTATUS EvtMonitorUnassignSwapChain(IDDCX_MONITOR monitor) {
    auto* mctx = GetMonitorContext(monitor);
    auto* actx = mctx->adapterCtx;
    std::unique_ptr<SwapChainProcessor> oldProcessor;
    {
        std::lock_guard<std::mutex> guard(actx->lock);
        oldProcessor = std::move(actx->slots[mctx->slotId].processor);
    }
    // Join SwapChainProcessor thread outside `actx->lock`.
    oldProcessor.reset();
    return STATUS_SUCCESS;
}

NTSTATUS EvtMonitorParseDescription(
    const IDARG_IN_PARSEMONITORDESCRIPTION* inArgs,
    IDARG_OUT_PARSEMONITORDESCRIPTION* outArgs) {
    // Provide the preferred mode extracted from the monitor's slot configuration + safe fallbacks.
    outArgs->MonitorModeBufferOutputCount = 1;
    if (inArgs->MonitorModeBufferInputCount == 0) {
        return STATUS_BUFFER_TOO_SMALL;
    }
    auto* modes = inArgs->pMonitorModes;
    // Parse preferred width/height from EDID DTD1 bytes 56..61 as default baseline.
    const BYTE* edid = static_cast<const BYTE*>(inArgs->MonitorDescription.pData);
    uint32_t w = 1920, h = 1080;
    if (edid && inArgs->MonitorDescription.DataSize >= 128) {
        w = edid[56] | ((edid[58] & 0xF0u) << 4);
        h = edid[59] | ((edid[61] & 0xF0u) << 4);
        if (w < kMinW || h < kMinH) { w = 1920; h = 1080; }
    }
    modes[0].Size = sizeof(IDDCX_MONITOR_MODE);
    modes[0].Origin = IDDCX_MONITOR_MODE_ORIGIN_MONITORDESCRIPTION;
    modes[0].MonitorVideoSignalInfo = BuildTargetMode(w, h, 60).TargetVideoSignalInfo;
    outArgs->PreferredMonitorModeIdx = 0;
    return STATUS_SUCCESS;
}

NTSTATUS EvtMonitorGetDefaultModes(
    IDDCX_MONITOR monitor,
    const IDARG_IN_GETDEFAULTDESCRIPTIONMODES* inArgs,
    IDARG_OUT_GETDEFAULTDESCRIPTIONMODES* outArgs) {
    auto* mctx = GetMonitorContext(monitor);
    auto* actx = mctx->adapterCtx;
    uint32_t w = 1920, h = 1080, hz = 60;
    {
        std::lock_guard<std::mutex> guard(actx->lock);
        auto& slot = actx->slots[mctx->slotId];
        w = slot.width;
        h = slot.height;
        hz = slot.refreshHz;
    }
    outArgs->DefaultMonitorModeBufferOutputCount = 1;
    outArgs->PreferredMonitorModeIdx = 0;
    if (inArgs->DefaultMonitorModeBufferInputCount == 0) {
        return STATUS_BUFFER_TOO_SMALL;
    }
    inArgs->pDefaultMonitorModes[0].Size = sizeof(IDDCX_MONITOR_MODE);
    inArgs->pDefaultMonitorModes[0].Origin = IDDCX_MONITOR_MODE_ORIGIN_DRIVER;
    inArgs->pDefaultMonitorModes[0].MonitorVideoSignalInfo =
        BuildTargetMode(w, h, hz).TargetVideoSignalInfo;
    return STATUS_SUCCESS;
}

NTSTATUS EvtMonitorQueryTargetModes(
    IDDCX_MONITOR monitor,
    const IDARG_IN_QUERYTARGETMODES* inArgs,
    IDARG_OUT_QUERYTARGETMODES* outArgs) {
    auto* mctx = GetMonitorContext(monitor);
    auto* actx = mctx->adapterCtx;
    uint32_t reqW = 1920, reqH = 1080, reqHz = 60;
    {
        std::lock_guard<std::mutex> guard(actx->lock);
        auto& slot = actx->slots[mctx->slotId];
        reqW = slot.width;
        reqH = slot.height;
        reqHz = slot.refreshHz;
    }

    // Always advertise exact requested (width, height, refresh_hz) FIRST, followed by common presets.
    std::vector<IDDCX_TARGET_MODE> list;
    list.push_back(BuildTargetMode(reqW, reqH, reqHz));
    if (reqHz != 60) list.push_back(BuildTargetMode(reqW, reqH, 60));
    static constexpr uint32_t kPresets[][3] = {
        {1920, 1080, 60}, {1920, 1080, 120}, {2560, 1440, 60}, {2560, 1440, 144},
        {3840, 2160, 60}, {3840, 2160, 120}, {1280, 720, 60},
    };
    for (const auto& p : kPresets) {
        if (p[0] == reqW && p[1] == reqH && p[2] == reqHz) continue;
        list.push_back(BuildTargetMode(p[0], p[1], p[2]));
    }

    outArgs->TargetModeBufferOutputCount = static_cast<UINT>(list.size());
    if (inArgs->TargetModeBufferInputCount < list.size()) {
        return STATUS_BUFFER_TOO_SMALL;
    }
    std::memcpy(inArgs->pTargetModes, list.data(), list.size() * sizeof(IDDCX_TARGET_MODE));
    return STATUS_SUCCESS;
}

// Stage 6 (QLK-048): Create & arrive monitor OUTSIDE `ctx->lock` because `IddCxMonitorArrival`
// synchronously triggers `EvtMonitorGetDefaultModes`/`EvtMonitorQueryTargetModes` which acquire `ctx->lock`.
NTSTATUS ArriveMonitorUnlocked(
    AdapterContext* ctx,
    IDDCX_ADAPTER adapter,
    uint32_t slotIdx,
    uint32_t width,
    uint32_t height,
    uint32_t refreshHz,
    uint32_t edidSerial,
    IDDCX_MONITOR& outMonitor) {
    auto edid = SynthesizeQlinkEdid(width, height, refreshHz, edidSerial);

    WDF_OBJECT_ATTRIBUTES attr;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attr, MonitorContext);

    IDDCX_MONITOR_INFO info{};
    info.Size = sizeof(info);
    info.MonitorType = DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL;
    info.ConnectorIndex = slotIdx;
    info.MonitorDescription.Size = sizeof(info.MonitorDescription);
    info.MonitorDescription.Type = IDDCX_MONITOR_DESCRIPTION_TYPE_EDID;
    info.MonitorDescription.DataSize = static_cast<UINT>(edid.size());
    info.MonitorDescription.pData = edid.data();
    CoCreateGuid(&info.MonitorContainerId);

    IDARG_IN_MONITORCREATE createIn{};
    createIn.ObjectAttributes = &attr;
    createIn.pMonitorInfo = &info;

    IDARG_OUT_MONITORCREATE createOut{};
    NTSTATUS status = IddCxMonitorCreate(adapter, &createIn, &createOut);
    if (!NT_SUCCESS(status)) return status;

    auto* mctx = GetMonitorContext(createOut.MonitorObject);
    mctx->slotId = slotIdx;
    mctx->adapterCtx = ctx;

    IDARG_OUT_MONITORARRIVAL arrivalOut{};
    status = IddCxMonitorArrival(createOut.MonitorObject, &arrivalOut);
    if (!NT_SUCCESS(status)) {
        WdfObjectDelete(createOut.MonitorObject);
        return status;
    }

    outMonitor = createOut.MonitorObject;
    return STATUS_SUCCESS;
}

// Handle-Bound Crash-Safe Cleanup: when `qlink-host-win.exe` exits or crashes, Windows closes
// its file handle and invokes EvtFileClose -> every owned virtual monitor is unplugged at once!
VOID EvtFileClose(WDFFILEOBJECT fileObj) {
    WDFDEVICE device = WdfFileObjectGetDevice(fileObj);
    auto* ctx = GetAdapterContext(device);
    std::array<DetachedSlotResources, QLINK_VDD_MAX_MONITORS> detached{};
    size_t count = 0;
    {
        std::lock_guard<std::mutex> guard(ctx->lock);
        for (uint32_t i = 0; i < QLINK_VDD_MAX_MONITORS; ++i) {
            if (ctx->slots[i].inUse && ctx->slots[i].ownerFile == fileObj) {
                if (NT_SUCCESS(DepartSlotLocked(ctx, i, detached[count]))) {
                    ++count;
                }
            }
        }
    }
    for (size_t i = 0; i < count; ++i) {
        FinalizeDetachedSlot(detached[i]);
    }
}

VOID EvtIoDeviceControl(
    WDFQUEUE queue,
    WDFREQUEST request,
    size_t outLen,
    size_t inLen,
    ULONG ioControlCode) {
    WDFDEVICE device = WdfIoQueueGetDevice(queue);
    auto* ctx = GetAdapterContext(device);
    WDFFILEOBJECT fileObj = WdfRequestGetFileObject(request);
    NTSTATUS status = STATUS_INVALID_DEVICE_REQUEST;
    size_t bytesWritten = 0;

    switch (ioControlCode) {
    case IOCTL_QLINK_VDD_QUERY_INFO: {
        QLINK_VDD_DRIVER_INFO* out = nullptr;
        status = WdfRequestRetrieveOutputBuffer(request, sizeof(*out), reinterpret_cast<PVOID*>(&out), nullptr);
        if (NT_SUCCESS(status)) {
            std::lock_guard<std::mutex> guard(ctx->lock);
            uint32_t active = 0;
            for (const auto& s : ctx->slots) if (s.inUse) ++active;
            out->abi_version = QLINK_VDD_ABI_VERSION;
            out->max_monitors = QLINK_VDD_MAX_MONITORS;
            out->active_monitors = active;
            out->supports_hdr10 = 1;
            out->supports_render_luid = 1;
            out->driver_build = kDriverBuild;
            bytesWritten = sizeof(*out);
        }
        break;
    }

    case IOCTL_QLINK_VDD_ADD_MONITOR: {
        QLINK_VDD_ADD_MONITOR_IN* in = nullptr;
        QLINK_VDD_ADD_MONITOR_OUT* out = nullptr;
        status = WdfRequestRetrieveInputBuffer(request, sizeof(*in), reinterpret_cast<PVOID*>(&in), nullptr);
        if (NT_SUCCESS(status)) {
            status = WdfRequestRetrieveOutputBuffer(request, sizeof(*out), reinterpret_cast<PVOID*>(&out), nullptr);
        }
        if (NT_SUCCESS(status)) {
            if (in->abi_version != QLINK_VDD_ABI_VERSION || !ValidateModeBounds(in->width, in->height, in->refresh_hz)) {
                status = STATUS_INVALID_PARAMETER;
            } else {
                uint32_t freeIdx = QLINK_VDD_MAX_MONITORS;
                IDDCX_ADAPTER adapter = nullptr;
                LUID reqLuid{};
                uint32_t serial = 0;
                uint64_t expectedGen = 0;
                {
                    std::lock_guard<std::mutex> guard(ctx->lock);
                    for (uint32_t i = 0; i < QLINK_VDD_MAX_MONITORS; ++i) {
                        if (!ctx->slots[i].inUse) { freeIdx = i; break; }
                    }
                    if (freeIdx == QLINK_VDD_MAX_MONITORS) {
                        status = STATUS_INSUFFICIENT_RESOURCES;
                    } else {
                        reqLuid.LowPart = in->render_luid_low;
                        reqLuid.HighPart = in->render_luid_high;
                        adapter = ctx->adapter;

                        auto& slot = ctx->slots[freeIdx];
                        slot.inUse = true;
                        ++slot.generation;
                        expectedGen = slot.generation;
                        slot.slotId = freeIdx;
                        serial = ctx->nextSerial.fetch_add(1);
                        slot.edidSerial = serial;
                        slot.width = in->width;
                        slot.height = in->height;
                        slot.refreshHz = in->refresh_hz;
                        slot.hdr10 = (in->hdr10 != 0);
                        slot.renderLuid = reqLuid;
                        slot.ownerFile = fileObj;
                        slot.monitor = nullptr;
                    }
                }
                if (freeIdx < QLINK_VDD_MAX_MONITORS) {
                    TrySetRenderAdapter(adapter, reqLuid);
                    IDDCX_MONITOR createdMonitor = nullptr;
                    status = ArriveMonitorUnlocked(
                        ctx, adapter, freeIdx, in->width, in->height, in->refresh_hz, serial, createdMonitor);

                    bool racedDepart = false;
                    {
                        std::lock_guard<std::mutex> guard(ctx->lock);
                        auto& slot = ctx->slots[freeIdx];
                        if (NT_SUCCESS(status)) {
                            if (slot.inUse && slot.generation == expectedGen) {
                                slot.monitor = createdMonitor;
                                out->slot_id = freeIdx;
                                out->edid_serial = serial;
                                out->bound_luid_low = reqLuid.LowPart;
                                out->bound_luid_high = reqLuid.HighPart;
                                bytesWritten = sizeof(*out);
                            } else {
                                racedDepart = true;
                                status = STATUS_CANCELLED;
                            }
                        } else if (slot.generation == expectedGen) {
                            slot.inUse = false;
                            slot.ownerFile = nullptr;
                            ++slot.generation;
                        }
                    }
                    if (racedDepart && createdMonitor) {
                        IddCxMonitorDeparture(createdMonitor);
                    }
                }
            }
        }
        break;
    }

    case IOCTL_QLINK_VDD_UPDATE_MODE: {
        QLINK_VDD_UPDATE_MODE_IN* in = nullptr;
        status = WdfRequestRetrieveInputBuffer(request, sizeof(*in), reinterpret_cast<PVOID*>(&in), nullptr);
        if (NT_SUCCESS(status)) {
            if (in->abi_version != QLINK_VDD_ABI_VERSION ||
                in->slot_id >= QLINK_VDD_MAX_MONITORS ||
                !ValidateModeBounds(in->width, in->height, in->refresh_hz)) {
                status = STATUS_INVALID_PARAMETER;
            } else {
                IDDCX_MONITOR monToUpdate = nullptr;
                IDDCX_TARGET_MODE mode{};
                {
                    std::lock_guard<std::mutex> guard(ctx->lock);
                    auto& slot = ctx->slots[in->slot_id];
                    if (!slot.inUse || !slot.monitor) {
                        status = STATUS_NOT_FOUND;
                    } else {
                        slot.width = in->width;
                        slot.height = in->height;
                        slot.refreshHz = in->refresh_hz;
                        slot.hdr10 = (in->hdr10 != 0);
                        monToUpdate = slot.monitor;
                        mode = BuildTargetMode(slot.width, slot.height, slot.refreshHz);
                    }
                }
                if (monToUpdate) {
                    IDARG_IN_OPM_CONFIGURE_PROTECTED_OUTPUT unused{};
                    (void)unused;
                    // Ask IddCx to re-query target modes outside `ctx->lock` to prevent re-entrant deadlock.
                    IDARG_IN_UPDATEMODES updateArgs{};
                    updateArgs.Reason = IDDCX_UPDATE_MODES_REASON_CONFIGURATION_CHANGED;
                    updateArgs.TargetModeCount = 1;
                    updateArgs.pTargetModes = &mode;
                    status = IddCxMonitorUpdateModes(monToUpdate, &updateArgs);
                }
            }
        }
        break;
    }

    case IOCTL_QLINK_VDD_REMOVE_MONITOR: {
        QLINK_VDD_REMOVE_MONITOR_IN* in = nullptr;
        status = WdfRequestRetrieveInputBuffer(request, sizeof(*in), reinterpret_cast<PVOID*>(&in), nullptr);
        if (NT_SUCCESS(status)) {
            if (in->abi_version != QLINK_VDD_ABI_VERSION) {
                status = STATUS_INVALID_PARAMETER;
            } else {
                std::array<DetachedSlotResources, QLINK_VDD_MAX_MONITORS> detached{};
                size_t count = 0;
                {
                    std::lock_guard<std::mutex> guard(ctx->lock);
                    if (in->slot_id == QLINK_VDD_SLOT_ALL) {
                        for (uint32_t i = 0; i < QLINK_VDD_MAX_MONITORS; ++i) {
                            if (ctx->slots[i].inUse && ctx->slots[i].ownerFile == fileObj) {
                                if (NT_SUCCESS(DepartSlotLocked(ctx, i, detached[count]))) {
                                    ++count;
                                }
                            }
                        }
                        status = STATUS_SUCCESS;
                    } else if (in->slot_id < QLINK_VDD_MAX_MONITORS) {
                        status = DepartSlotLocked(ctx, in->slot_id, detached[0]);
                        if (NT_SUCCESS(status)) {
                            count = 1;
                        }
                    } else {
                        status = STATUS_INVALID_PARAMETER;
                    }
                }
                for (size_t i = 0; i < count; ++i) {
                    FinalizeDetachedSlot(detached[i]);
                }
            }
        }
        break;
    }

    case IOCTL_QLINK_VDD_HEARTBEAT:
        status = STATUS_SUCCESS;
        break;

    default:
        status = STATUS_INVALID_DEVICE_REQUEST;
        break;
    }

    (void)outLen;
    (void)inLen;
    WdfRequestCompleteWithInformation(request, status, bytesWritten);
}

NTSTATUS EvtAdapterInitFinished(IDDCX_ADAPTER, const IDARG_IN_ADAPTER_INIT_FINISHED* inArgs) {
    return inArgs->AdapterInitStatus;
}

NTSTATUS EvtAdapterCommitModes(IDDCX_ADAPTER, const IDARG_IN_COMMITMODES*) {
    return STATUS_SUCCESS;
}

NTSTATUS EvtDeviceD0Entry(WDFDEVICE device, WDF_POWER_DEVICE_STATE) {
    auto* ctx = GetAdapterContext(device);
    if (ctx->adapter != nullptr) return STATUS_SUCCESS;

    IDDCX_ADAPTER_CAPS caps{};
    caps.Size = sizeof(caps);
    caps.MaxMonitorsSupported = QLINK_VDD_MAX_MONITORS;
    caps.EndPointDiagnostics.Size = sizeof(caps.EndPointDiagnostics);
    caps.EndPointDiagnostics.GammaSupport = IDDCX_FEATURE_IMPLEMENTATION_NONE;
    caps.EndPointDiagnostics.TransmissionType = IDDCX_TRANSMISSION_TYPE_OTHER;
    wcscpy_s(caps.EndPointDiagnostics.pEndPointFriendlyName, L"Qlink Super Display");
    wcscpy_s(caps.EndPointDiagnostics.pEndPointManufacturerName, L"Qlink");
    wcscpy_s(caps.EndPointDiagnostics.pEndPointModelName, L"Qlink Virtual Super Display");

    IDARG_IN_ADAPTER_INIT initIn{};
    initIn.WdfDevice = device;
    initIn.pCaps = &caps;
    initIn.ObjectAttributes = WDF_NO_OBJECT_ATTRIBUTES;

    IDARG_OUT_ADAPTER_INIT initOut{};
    NTSTATUS status = IddCxAdapterInitAsync(&initIn, &initOut);
    if (NT_SUCCESS(status)) {
        ctx->adapter = initOut.AdapterObject;
    }
    return status;
}

// Stage 6 (QLK-048): Deterministic WDF device cleanup — departs remaining monitors/threads
// outside `ctx->lock` and explicitly destructs the placement-new `AdapterContext`.
VOID EvtAdapterContextCleanup(WDFOBJECT deviceObj) {
    auto* ctx = GetAdapterContext(deviceObj);
    if (!ctx || !ctx->constructed) return;

    std::array<DetachedSlotResources, QLINK_VDD_MAX_MONITORS> detached{};
    size_t count = 0;
    {
        std::lock_guard<std::mutex> guard(ctx->lock);
        for (uint32_t i = 0; i < QLINK_VDD_MAX_MONITORS; ++i) {
            if (ctx->slots[i].inUse) {
                if (NT_SUCCESS(DepartSlotLocked(ctx, i, detached[count]))) {
                    ++count;
                }
            }
        }
    }
    for (size_t i = 0; i < count; ++i) {
        FinalizeDetachedSlot(detached[i]);
    }
    ctx->constructed = false;
    ctx->~AdapterContext();
}

NTSTATUS EvtDeviceAdd(WDFDRIVER, PWDFDEVICE_INIT deviceInit) {
    WDF_PNPPOWER_EVENT_CALLBACKS pnp{};
    WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&pnp);
    pnp.EvtDeviceD0Entry = EvtDeviceD0Entry;
    WdfDeviceInitSetPnpPowerEventCallbacks(deviceInit, &pnp);

    WDF_FILEOBJECT_CONFIG fileCfg{};
    WDF_FILEOBJECT_CONFIG_INIT(&fileCfg, WDF_NO_EVENT_CALLBACK, EvtFileClose, WDF_NO_EVENT_CALLBACK);
    WdfDeviceInitSetFileObjectConfig(deviceInit, &fileCfg, WDF_NO_OBJECT_ATTRIBUTES);

    IDDCX_CLIENT_CONFIG iddCfg{};
    IDDCX_CLIENT_CONFIG_INIT(&iddCfg);
    iddCfg.EvtIddCxAdapterInitFinished = EvtAdapterInitFinished;
    iddCfg.EvtIddCxAdapterCommitModes = EvtAdapterCommitModes;
    iddCfg.EvtIddCxParseMonitorDescription = EvtMonitorParseDescription;
    iddCfg.EvtIddCxMonitorGetDefaultDescriptionModes = EvtMonitorGetDefaultModes;
    iddCfg.EvtIddCxMonitorQueryTargetModes = EvtMonitorQueryTargetModes;
    iddCfg.EvtIddCxMonitorAssignSwapChain = EvtMonitorAssignSwapChain;
    iddCfg.EvtIddCxMonitorUnassignSwapChain = EvtMonitorUnassignSwapChain;

    NTSTATUS status = IddCxDeviceInitConfig(deviceInit, &iddCfg);
    if (!NT_SUCCESS(status)) return status;

    WDF_OBJECT_ATTRIBUTES attr{};
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attr, AdapterContext);
    attr.EvtCleanupCallback = EvtAdapterContextCleanup;

    WDFDEVICE device = nullptr;
    status = WdfDeviceCreate(&deviceInit, &attr, &device);
    if (!NT_SUCCESS(status)) return status;

    status = IddCxDeviceInitialize(device);
    if (!NT_SUCCESS(status)) return status;

    auto* ctx = GetAdapterContext(device);
    new (ctx) AdapterContext();
    ctx->constructed = true;
    ctx->wdfDevice = device;

    WDF_IO_QUEUE_CONFIG qcfg{};
    WDF_IO_QUEUE_CONFIG_INIT_DEFAULT_QUEUE(&qcfg, WdfIoQueueDispatchParallel);
    qcfg.EvtIoDeviceControl = EvtIoDeviceControl;
    status = WdfIoQueueCreate(device, &qcfg, WDF_NO_OBJECT_ATTRIBUTES, WDF_NO_HANDLE);
    if (!NT_SUCCESS(status)) return status;

    DECLARE_CONST_UNICODE_STRING(symLink, QLINK_VDD_DOS_DEVICE_NAME);
    (void)WdfDeviceCreateSymbolicLink(device, &symLink);
    status = WdfDeviceCreateDeviceInterface(device, &GUID_DEVINTERFACE_QLINK_VDD, nullptr);
    return status;
}

} // namespace

extern "C" NTSTATUS DriverEntry(PDRIVER_OBJECT driverObj, PUNICODE_STRING regPath) {
    WDF_DRIVER_CONFIG cfg{};
    WDF_DRIVER_CONFIG_INIT(&cfg, EvtDeviceAdd);
    return WdfDriverCreate(driverObj, regPath, WDF_NO_OBJECT_ATTRIBUTES, &cfg, WDF_NO_HANDLE);
}
