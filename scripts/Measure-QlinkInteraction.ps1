# Run manually on the Windows viewer. The remote desktop must show
# interaction-target.html full screen. Reads just the center pixel, no recording.
[CmdletBinding()]
param([ValidateRange(1,500)][int]$Samples=30, [switch]$SelfTest)
$ErrorActionPreference = 'Stop'
if (-not ('QlinkInteractionProbeV4' -as [type])) {
Add-Type -TypeDefinition @'
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading;
public static class QlinkInteractionProbeV4 {
  [DllImport("user32.dll")] static extern IntPtr GetDC(IntPtr window);
  [DllImport("user32.dll")] static extern int ReleaseDC(IntPtr window, IntPtr dc);
  [DllImport("user32.dll")] static extern int GetSystemMetrics(int code);
  [DllImport("user32.dll")] static extern short GetAsyncKeyState(int key);
  [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr dpiContext);
  [DllImport("user32.dll")] static extern IntPtr MonitorFromPoint(POINT pt, uint flags);
  [DllImport("gdi32.dll")] static extern IntPtr CreateCompatibleDC(IntPtr hdc);
  [DllImport("gdi32.dll")] static extern bool DeleteDC(IntPtr hdc);
  [DllImport("gdi32.dll")] static extern IntPtr SelectObject(IntPtr hdc, IntPtr hgdiobj);
  [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr hObject);
  [DllImport("gdi32.dll")] static extern bool BitBlt(IntPtr hdcDest, int xDest, int yDest, int w, int h, IntPtr hdcSrc, int xSrc, int ySrc, uint rop);
  [DllImport("gdi32.dll")] static extern IntPtr CreateDIBSection(IntPtr hdc, ref BITMAPINFO pbmi, uint iUsage, out IntPtr ppvBits, IntPtr hSection, uint dwOffset);
  [DllImport("winmm.dll")] static extern uint timeBeginPeriod(uint uPeriod);
  [DllImport("winmm.dll")] static extern uint timeEndPeriod(uint uPeriod);
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern IntPtr CreateWaitableTimerExW(IntPtr lpTimerAttributes, string lpTimerName, uint dwFlags, uint dwDesiredAccess);
  [DllImport("kernel32.dll")] static extern bool SetWaitableTimer(IntPtr hTimer, ref long pDueTime, int lPeriod, IntPtr pfnCompletionRoutine, IntPtr lpArgToCompletionRoutine, bool fResume);
  [DllImport("kernel32.dll")] static extern uint WaitForSingleObject(IntPtr hHandle, uint dwMilliseconds);
  [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr hObject);
  [DllImport("dxgi.dll")] static extern int CreateDXGIFactory1(ref Guid riid, out IntPtr factory);
  [DllImport("d3d11.dll")] static extern int D3D11CreateDevice(
    IntPtr pAdapter, uint driverType, IntPtr software, uint flags,
    [In] uint[] featureLevels, uint featureLevelCount, uint sdkVersion,
    out IntPtr ppDevice, out uint pFeatureLevel, out IntPtr ppImmediateContext);
  [DllImport("d3d11.dll")] static extern int CreateDirect3D11DeviceFromDXGIDevice(IntPtr dxgiDevice, out IntPtr graphicsDevice);
  [DllImport("combase.dll")] static extern int RoInitialize(uint initType);
  [DllImport("combase.dll")] static extern void RoUninitialize();
  [DllImport("combase.dll", CharSet = CharSet.Unicode)] static extern int WindowsCreateString(string src, uint len, out IntPtr hstring);
  [DllImport("combase.dll")] static extern int WindowsDeleteString(IntPtr hstring);
  [DllImport("combase.dll")] static extern int RoGetActivationFactory(IntPtr activatableClassId, ref Guid iid, out IntPtr factory);

  const uint SRCCOPY = 0x00CC0020;
  const int DXGI_ERROR_WAIT_TIMEOUT = unchecked((int)0x887A0027);
  const uint DXGI_FORMAT_B8G8R8A8_UNORM = 87;
  const uint DXGI_FORMAT_B8G8R8A8_UNORM_SRGB = 91;

  static Guid IID_IDXGIFactory1 = new Guid("770aae78-f26f-4dba-a829-253c83d1b387");
  static Guid IID_IDXGIDevice = new Guid("54ec77fa-1377-44e6-8c32-88fd5f44c84c");
  static Guid IID_IDXGIOutput1 = new Guid("00cddea8-939b-4b83-a340-a685226666cc");
  static Guid IID_IDXGIOutput5 = new Guid("80a07424-ab52-42eb-833c-0c42fd282d98");
  static Guid IID_ID3D11Texture2D = new Guid("6f15aaf2-d208-4e89-9ab4-489535d34f9c");
  static Guid IID_IGraphicsCaptureItemInterop = new Guid("3628e81b-3cac-4c60-b7f4-23ce0e0c3356");
  static Guid IID_IGraphicsCaptureItem = new Guid("79c3f95b-31f7-4ec2-a464-632ef5d30760");
  static Guid IID_IDirect3D11CaptureFramePoolStatics2 = new Guid("589b103f-6bbc-5df5-a991-02e28b3b66d5");
  static Guid IID_IDirect3DDxgiInterfaceAccess = new Guid("a9b3d012-3df2-4ee3-b8d1-8695f457d3c1");
  static Guid IID_IClosable = new Guid("30d5a829-7fa4-4026-83bb-d75bae4ea99e");

  [StructLayout(LayoutKind.Sequential)] struct POINT { public int X, Y; }
  [StructLayout(LayoutKind.Sequential)] struct SizeInt32 { public int Width, Height; }

  [StructLayout(LayoutKind.Sequential)]
  struct BITMAPINFOHEADER {
    public uint biSize;
    public int biWidth, biHeight;
    public ushort biPlanes, biBitCount;
    public uint biCompression, biSizeImage;
    public int biXPelsPerMeter, biYPelsPerMeter;
    public uint biClrUsed, biClrImportant;
  }

  [StructLayout(LayoutKind.Sequential)]
  struct BITMAPINFO {
    public BITMAPINFOHEADER bmiHeader;
    public uint bmiColors;
  }

  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  struct DXGI_OUTPUT_DESC {
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string DeviceName;
    public int Left, Top, Right, Bottom;
    public int AttachedToDesktop;
    public uint Rotation;
    public IntPtr Monitor;
  }

  [StructLayout(LayoutKind.Sequential)]
  struct D3D11_TEXTURE2D_DESC {
    public uint Width, Height, MipLevels, ArraySize, Format;
    public uint SampleCount, SampleQuality;
    public uint Usage, BindFlags, CPUAccessFlags, MiscFlags;
  }

  [StructLayout(LayoutKind.Sequential)]
  struct D3D11_BOX {
    public uint left, top, front, right, bottom, back;
  }

  [StructLayout(LayoutKind.Sequential)]
  struct D3D11_MAPPED_SUBRESOURCE {
    public IntPtr pData;
    public uint RowPitch, DepthPitch;
  }

  [StructLayout(LayoutKind.Sequential)]
  struct DXGI_OUTDUPL_FRAME_INFO {
    public long LastPresentTime, LastMouseUpdateTime;
    public uint AccumulatedFrames;
    public int RectsCoalesced, ProtectedContentMaskedOut;
    public int PointerPosX, PointerPosY, PointerVisible;
    public uint TotalMetadataBufferSize, PointerShapeBufferSize;
  }

  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int QueryInterfaceFn(IntPtr self, ref Guid iid, out IntPtr ppv);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate uint ReleaseFn(IntPtr self);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int EnumAdapters1Fn(IntPtr self, uint index, out IntPtr adapter);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int EnumOutputsFn(IntPtr self, uint index, out IntPtr output);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int GetOutputDescFn(IntPtr self, out DXGI_OUTPUT_DESC desc);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int DuplicateOutputFn(IntPtr self, IntPtr device, out IntPtr duplication);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int DuplicateOutput1Fn(IntPtr self, IntPtr device, uint flags, uint fmtCount, [In] uint[] fmts, out IntPtr duplication);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int AcquireNextFrameFn(IntPtr self, uint timeoutMs, out DXGI_OUTDUPL_FRAME_INFO info, out IntPtr resource);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int ReleaseFrameFn(IntPtr self);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int CreateTexture2DFn(IntPtr self, ref D3D11_TEXTURE2D_DESC desc, IntPtr initialData, out IntPtr tex);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate void Texture2DGetDescFn(IntPtr self, out D3D11_TEXTURE2D_DESC desc);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int MapFn(IntPtr self, IntPtr resource, uint subresource, uint mapType, uint mapFlags, out D3D11_MAPPED_SUBRESOURCE mapped);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate void UnmapFn(IntPtr self, IntPtr resource, uint subresource);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate void CopySubresourceRegionFn(IntPtr self, IntPtr dst, uint dstSub, uint dstX, uint dstY, uint dstZ, IntPtr src, uint srcSub, ref D3D11_BOX srcBox);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int CreateForMonitorFn(IntPtr self, IntPtr hMonitor, ref Guid iid, out IntPtr item);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int GetItemSizeFn(IntPtr self, out SizeInt32 size);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int CreateFreeThreadedFn(IntPtr self, IntPtr d3dDevice, int pixelFormat, int numBuffers, SizeInt32 size, out IntPtr pool);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int TryGetNextFrameFn(IntPtr self, out IntPtr frame);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int CreateCaptureSessionFn(IntPtr self, IntPtr item, out IntPtr session);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int StartCaptureFn(IntPtr self);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int GetFrameSurfaceFn(IntPtr self, out IntPtr surface);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int GetDxgiInterfaceFn(IntPtr self, ref Guid iid, out IntPtr obj);
  [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int CloseFn(IntPtr self);

  static T Vtbl<T>(IntPtr comObj, int slot) where T : class {
    IntPtr vtable = Marshal.ReadIntPtr(comObj);
    IntPtr fnPtr = Marshal.ReadIntPtr(vtable, slot * IntPtr.Size);
    return (T)(object)Marshal.GetDelegateForFunctionPointer(fnPtr, typeof(T));
  }
  static int ComQueryInterface(IntPtr comObj, ref Guid iid, out IntPtr ppv) {
    return Vtbl<QueryInterfaceFn>(comObj, 0)(comObj, ref iid, out ppv);
  }
  static void ComRelease(ref IntPtr comObj) {
    if (comObj != IntPtr.Zero) {
      Vtbl<ReleaseFn>(comObj, 2)(comObj);
      comObj = IntPtr.Zero;
    }
  }
  static void ComCloseAndRelease(ref IntPtr comObj) {
    if (comObj != IntPtr.Zero) {
      IntPtr closable;
      if (ComQueryInterface(comObj, ref IID_IClosable, out closable) >= 0 && closable != IntPtr.Zero) {
        try { Vtbl<CloseFn>(closable, 6)(closable); } catch {}
        ComRelease(ref closable);
      }
      ComRelease(ref comObj);
    }
  }

  sealed class FastPixelSampler : IDisposable {
    IntPtr screenDc;
    IntPtr memDc;
    IntPtr dib;
    IntPtr oldObj;
    IntPtr bits;
    public FastPixelSampler() {
      screenDc = GetDC(IntPtr.Zero);
      if (screenDc == IntPtr.Zero) throw new InvalidOperationException("Desktop unavailable");
      memDc = CreateCompatibleDC(screenDc);
      if (memDc == IntPtr.Zero) { ReleaseDC(IntPtr.Zero, screenDc); screenDc = IntPtr.Zero; throw new InvalidOperationException("CreateCompatibleDC failed"); }
      var bmi = new BITMAPINFO();
      bmi.bmiHeader.biSize = (uint)Marshal.SizeOf(typeof(BITMAPINFOHEADER));
      bmi.bmiHeader.biWidth = 1;
      bmi.bmiHeader.biHeight = -1;
      bmi.bmiHeader.biPlanes = 1;
      bmi.bmiHeader.biBitCount = 32;
      bmi.bmiHeader.biCompression = 0; // BI_RGB
      dib = CreateDIBSection(memDc, ref bmi, 0, out bits, IntPtr.Zero, 0);
      if (dib == IntPtr.Zero || bits == IntPtr.Zero) {
        if (dib != IntPtr.Zero) { DeleteObject(dib); dib = IntPtr.Zero; }
        DeleteDC(memDc); memDc = IntPtr.Zero;
        ReleaseDC(IntPtr.Zero, screenDc); screenDc = IntPtr.Zero;
        bits = IntPtr.Zero;
        throw new InvalidOperationException("CreateDIBSection failed");
      }
      oldObj = SelectObject(memDc, dib);
    }
    public int SampleRgb(int x, int y) {
      if (memDc == IntPtr.Zero || screenDc == IntPtr.Zero || bits == IntPtr.Zero) return -1;
      if (!BitBlt(memDc, 0, 0, 1, 1, screenDc, x, y, SRCCOPY)) return -1;
      return Marshal.ReadInt32(bits) & 0x00FFFFFF;
    }
    public int SampleCenter() {
      return SampleRgb(GetSystemMetrics(0) / 2, GetSystemMetrics(1) / 2);
    }
    public void Dispose() {
      if (memDc != IntPtr.Zero) {
        if (oldObj != IntPtr.Zero) { SelectObject(memDc, oldObj); oldObj = IntPtr.Zero; }
        DeleteDC(memDc);
        memDc = IntPtr.Zero;
      }
      if (dib != IntPtr.Zero) { DeleteObject(dib); dib = IntPtr.Zero; }
      if (screenDc != IntPtr.Zero) { ReleaseDC(IntPtr.Zero, screenDc); screenDc = IntPtr.Zero; }
      bits = IntPtr.Zero;
    }
  }

  // 3-tier adaptive center-pixel sampler:
  //   1. DXGI Desktop Duplication (1x1 GPU staging readback, <0.1ms idle)
  //   2. Windows Graphics Capture (WGC CreateFreeThreaded, works on hybrid Optimus & VDD, <0.1ms idle)
  //   3. GDI BitBlt + DIBSection (universal fallback)
  sealed class AdaptivePixelSampler : IDisposable {
    IntPtr prevDpi = IntPtr.Zero;
    bool roInit = false;
    IntPtr device, context, staging;
    // DXGI mode
    IntPtr duplication;
    AcquireNextFrameFn acquireFn;
    ReleaseFrameFn releaseFrameFn;
    // WGC mode
    IntPtr wgcDevice, wgcItem, wgcPool, wgcSession;
    TryGetNextFrameFn tryGetNextFrameFn;
    // Shared D3D11 helpers
    CopySubresourceRegionFn copyFn;
    MapFn mapFn;
    UnmapFn unmapFn;
    FastPixelSampler gdi;
    int lastRgb = -1;
    public string Backend { get; private set; }

    public AdaptivePixelSampler() {
      // Set per-monitor-v2 DPI awareness once for the sampler's lifetime so DXGI, WGC, and GDI fallback
      // all agree on physical primary monitor center coordinates (never reset before GDI initializes).
      try { prevDpi = SetThreadDpiAwarenessContext(new IntPtr(-4)); } catch {}
      try {
        if (TryInitDxgi()) {
          Backend = "DXGI-Duplication";
        } else if (TryInitWgc()) {
          Backend = "WGC-FreeThreaded";
        } else {
          gdi = new FastPixelSampler();
          Backend = "GDI-BitBlt";
        }
      } catch {
        Dispose();
        throw;
      }
    }

    bool CreateStagingAndBindContext() {
      var desc = new D3D11_TEXTURE2D_DESC {
        Width = 1, Height = 1, MipLevels = 1, ArraySize = 1,
        Format = DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleCount = 1, SampleQuality = 0,
        Usage = 3, // D3D11_USAGE_STAGING
        BindFlags = 0,
        CPUAccessFlags = 0x20000, // D3D11_CPU_ACCESS_READ
        MiscFlags = 0
      };
      if (Vtbl<CreateTexture2DFn>(device, 5)(device, ref desc, IntPtr.Zero, out staging) < 0 || staging == IntPtr.Zero) {
        return false;
      }
      copyFn = Vtbl<CopySubresourceRegionFn>(context, 46);
      mapFn = Vtbl<MapFn>(context, 14);
      unmapFn = Vtbl<UnmapFn>(context, 15);
      return true;
    }

    bool TryInitDxgi() {
      IntPtr factory = IntPtr.Zero;
      try {
        if (CreateDXGIFactory1(ref IID_IDXGIFactory1, out factory) < 0 || factory == IntPtr.Zero) return false;
        uint[] levels = new uint[] { 0xb000, 0xa100, 0xa000 };
        uint[] fmts = new uint[] { DXGI_FORMAT_B8G8R8A8_UNORM };
        for (uint ai = 0; ai < 8; ai++) {
          IntPtr adapter = IntPtr.Zero;
          if (Vtbl<EnumAdapters1Fn>(factory, 12)(factory, ai, out adapter) < 0 || adapter == IntPtr.Zero) break;
          try {
            for (uint oi = 0; oi < 8; oi++) {
              IntPtr output = IntPtr.Zero, out1 = IntPtr.Zero, out5 = IntPtr.Zero;
              if (Vtbl<EnumOutputsFn>(adapter, 7)(adapter, oi, out output) < 0 || output == IntPtr.Zero) break;
              try {
                DXGI_OUTPUT_DESC od;
                if (Vtbl<GetOutputDescFn>(output, 7)(output, out od) < 0 || od.AttachedToDesktop == 0) continue;
                if (od.Left != 0 || od.Top != 0) continue; // primary display
                uint actualLevel;
                if (D3D11CreateDevice(adapter, 0, IntPtr.Zero, 0x20, levels, (uint)levels.Length, 7,
                    out device, out actualLevel, out context) < 0 || device == IntPtr.Zero || context == IntPtr.Zero) {
                  DisposeGpu(); continue;
                }
                int dupHr = -1;
                if (ComQueryInterface(output, ref IID_IDXGIOutput5, out out5) >= 0 && out5 != IntPtr.Zero) {
                  dupHr = Vtbl<DuplicateOutput1Fn>(out5, 26)(out5, device, 0, 1, fmts, out duplication);
                }
                if ((dupHr < 0 || duplication == IntPtr.Zero) &&
                    ComQueryInterface(output, ref IID_IDXGIOutput1, out out1) >= 0 && out1 != IntPtr.Zero) {
                  dupHr = Vtbl<DuplicateOutputFn>(out1, 22)(out1, device, out duplication);
                }
                if (dupHr >= 0 && duplication != IntPtr.Zero && CreateStagingAndBindContext()) {
                  acquireFn = Vtbl<AcquireNextFrameFn>(duplication, 8);
                  releaseFrameFn = Vtbl<ReleaseFrameFn>(duplication, 14);
                  return true;
                }
                DisposeGpu();
              } finally {
                ComRelease(ref out5);
                ComRelease(ref out1);
                ComRelease(ref output);
              }
            }
          } finally {
            ComRelease(ref adapter);
          }
        }
        return false;
      } catch {
        DisposeGpu();
        return false;
      } finally {
        ComRelease(ref factory);
      }
    }

    bool TryInitWgc() {
      IntPtr dxgiDev = IntPtr.Zero, itemFactory = IntPtr.Zero, poolFactory = IntPtr.Zero;
      IntPtr hItemClass = IntPtr.Zero, hPoolClass = IntPtr.Zero;
      try {
        int roHr = RoInitialize(1); // MTA; S_OK (0) or S_FALSE (1) require matching RoUninitialize
        roInit = (roHr == 0 || roHr == 1);
        uint[] levels = new uint[] { 0xb000, 0xa100, 0xa000 };
        uint actualLevel;
        if (D3D11CreateDevice(IntPtr.Zero, 1, IntPtr.Zero, 0x20, levels, (uint)levels.Length, 7,
            out device, out actualLevel, out context) < 0 || device == IntPtr.Zero || context == IntPtr.Zero) {
          DisposeGpu(); return false;
        }
        if (!CreateStagingAndBindContext()) { DisposeGpu(); return false; }
        if (ComQueryInterface(device, ref IID_IDXGIDevice, out dxgiDev) < 0 || dxgiDev == IntPtr.Zero) {
          DisposeGpu(); return false;
        }
        if (CreateDirect3D11DeviceFromDXGIDevice(dxgiDev, out wgcDevice) < 0 || wgcDevice == IntPtr.Zero) {
          DisposeGpu(); return false;
        }
        IntPtr hMon = MonitorFromPoint(new POINT { X = 0, Y = 0 }, 1); // MONITOR_DEFAULTTOPRIMARY
        if (hMon == IntPtr.Zero) { DisposeGpu(); return false; }
        string itemClass = "Windows.Graphics.Capture.GraphicsCaptureItem";
        if (WindowsCreateString(itemClass, (uint)itemClass.Length, out hItemClass) < 0) { DisposeGpu(); return false; }
        if (RoGetActivationFactory(hItemClass, ref IID_IGraphicsCaptureItemInterop, out itemFactory) < 0 || itemFactory == IntPtr.Zero) {
          DisposeGpu(); return false;
        }
        if (Vtbl<CreateForMonitorFn>(itemFactory, 4)(itemFactory, hMon, ref IID_IGraphicsCaptureItem, out wgcItem) < 0 || wgcItem == IntPtr.Zero) {
          DisposeGpu(); return false;
        }
        SizeInt32 size;
        if (Vtbl<GetItemSizeFn>(wgcItem, 7)(wgcItem, out size) < 0 || size.Width <= 0 || size.Height <= 0) {
          DisposeGpu(); return false;
        }
        string poolClass = "Windows.Graphics.Capture.Direct3D11CaptureFramePool";
        if (WindowsCreateString(poolClass, (uint)poolClass.Length, out hPoolClass) < 0) { DisposeGpu(); return false; }
        if (RoGetActivationFactory(hPoolClass, ref IID_IDirect3D11CaptureFramePoolStatics2, out poolFactory) < 0 || poolFactory == IntPtr.Zero) {
          DisposeGpu(); return false;
        }
        if (Vtbl<CreateFreeThreadedFn>(poolFactory, 6)(poolFactory, wgcDevice, (int)DXGI_FORMAT_B8G8R8A8_UNORM, 2, size, out wgcPool) < 0 || wgcPool == IntPtr.Zero) {
          DisposeGpu(); return false;
        }
        if (Vtbl<CreateCaptureSessionFn>(wgcPool, 10)(wgcPool, wgcItem, out wgcSession) < 0 || wgcSession == IntPtr.Zero) {
          DisposeGpu(); return false;
        }
        if (Vtbl<StartCaptureFn>(wgcSession, 6)(wgcSession) < 0) {
          DisposeGpu(); return false;
        }
        tryGetNextFrameFn = Vtbl<TryGetNextFrameFn>(wgcPool, 7);
        return true;
      } catch {
        DisposeGpu();
        return false;
      } finally {
        ComRelease(ref poolFactory);
        ComRelease(ref itemFactory);
        ComRelease(ref dxgiDev);
        if (hPoolClass != IntPtr.Zero) WindowsDeleteString(hPoolClass);
        if (hItemClass != IntPtr.Zero) WindowsDeleteString(hItemClass);
      }
    }

    void SwitchToGdi() {
      DisposeGpu();
      if (gdi == null) gdi = new FastPixelSampler();
      Backend = "GDI-BitBlt";
    }

    int ReadCenterPixelFromTexture(IntPtr tex) {
      D3D11_TEXTURE2D_DESC srcDesc;
      Vtbl<Texture2DGetDescFn>(tex, 10)(tex, out srcDesc);
      if (srcDesc.Width == 0 || srcDesc.Height == 0 ||
          (srcDesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM && srcDesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM_SRGB)) {
        return -2; // unsupported format sentinel
      }
      uint cx = srcDesc.Width / 2, cy = srcDesc.Height / 2;
      var box = new D3D11_BOX { left = cx, top = cy, front = 0, right = cx + 1, bottom = cy + 1, back = 1 };
      copyFn(context, staging, 0, 0, 0, 0, tex, 0, ref box);
      D3D11_MAPPED_SUBRESOURCE mapped;
      if (mapFn(context, staging, 0, 1, 0, out mapped) < 0 || mapped.pData == IntPtr.Zero) {
        return lastRgb;
      }
      try {
        lastRgb = Marshal.ReadInt32(mapped.pData) & 0x00FFFFFF;
        return lastRgb;
      } finally {
        unmapFn(context, staging, 0);
      }
    }

    public int SampleCenter() {
      if (duplication != IntPtr.Zero) {
        DXGI_OUTDUPL_FRAME_INFO info;
        IntPtr resource = IntPtr.Zero;
        int hr = acquireFn(duplication, 0, out info, out resource);
        if (hr == DXGI_ERROR_WAIT_TIMEOUT) {
          if (lastRgb >= 0) return lastRgb;
          if (gdi == null) gdi = new FastPixelSampler();
          lastRgb = gdi.SampleCenter();
          return lastRgb;
        }
        if (hr < 0 || resource == IntPtr.Zero) {
          if (resource != IntPtr.Zero) ComRelease(ref resource);
          SwitchToGdi();
          return gdi.SampleCenter();
        }
        IntPtr tex = IntPtr.Zero;
        bool unsupported = false;
        int rgb = lastRgb;
        try {
          if (ComQueryInterface(resource, ref IID_ID3D11Texture2D, out tex) < 0 || tex == IntPtr.Zero) {
            unsupported = true;
          } else {
            rgb = ReadCenterPixelFromTexture(tex);
            if (rgb == -2) unsupported = true;
          }
        } finally {
          ComRelease(ref tex);
          ComRelease(ref resource);
          releaseFrameFn(duplication);
        }
        if (unsupported) {
          SwitchToGdi();
          return gdi.SampleCenter();
        }
        return rgb;
      }

      if (wgcPool != IntPtr.Zero) {
        // Drain to the latest queued WGC frame so we never measure a stale buffered frame.
        IntPtr latestFrame = IntPtr.Zero;
        while (true) {
          IntPtr nextFrame = IntPtr.Zero;
          int hr = tryGetNextFrameFn(wgcPool, out nextFrame);
          if (hr < 0) {
            ComCloseAndRelease(ref latestFrame);
            SwitchToGdi();
            return gdi.SampleCenter();
          }
          if (nextFrame == IntPtr.Zero) break;
          ComCloseAndRelease(ref latestFrame);
          latestFrame = nextFrame;
        }
        if (latestFrame == IntPtr.Zero) {
          if (lastRgb >= 0) return lastRgb;
          if (gdi == null) gdi = new FastPixelSampler();
          lastRgb = gdi.SampleCenter();
          return lastRgb;
        }
        IntPtr surface = IntPtr.Zero, access = IntPtr.Zero, tex = IntPtr.Zero;
        bool unsupported = false;
        int rgb = lastRgb;
        try {
          if (Vtbl<GetFrameSurfaceFn>(latestFrame, 6)(latestFrame, out surface) < 0 || surface == IntPtr.Zero ||
              ComQueryInterface(surface, ref IID_IDirect3DDxgiInterfaceAccess, out access) < 0 || access == IntPtr.Zero ||
              Vtbl<GetDxgiInterfaceFn>(access, 3)(access, ref IID_ID3D11Texture2D, out tex) < 0 || tex == IntPtr.Zero) {
            unsupported = true;
          } else {
            rgb = ReadCenterPixelFromTexture(tex);
            if (rgb == -2) unsupported = true;
          }
        } finally {
          ComRelease(ref tex);
          ComRelease(ref access);
          ComRelease(ref surface);
          ComCloseAndRelease(ref latestFrame);
        }
        if (unsupported) {
          SwitchToGdi();
          return gdi.SampleCenter();
        }
        return rgb;
      }

      return gdi.SampleCenter();
    }

    void DisposeGpu() {
      ComCloseAndRelease(ref wgcSession);
      ComCloseAndRelease(ref wgcPool);
      ComRelease(ref wgcItem);
      ComRelease(ref wgcDevice);
      ComRelease(ref staging);
      ComRelease(ref duplication);
      ComRelease(ref context);
      ComRelease(ref device);
      acquireFn = null;
      releaseFrameFn = null;
      tryGetNextFrameFn = null;
      copyFn = null;
      mapFn = null;
      unmapFn = null;
      if (roInit) {
        roInit = false;
        RoUninitialize();
      }
    }

    public void Dispose() {
      DisposeGpu();
      if (gdi != null) { gdi.Dispose(); gdi = null; }
      if (prevDpi != IntPtr.Zero) {
        IntPtr restore = prevDpi;
        prevDpi = IntPtr.Zero;
        try { SetThreadDpiAwarenessContext(restore); } catch {}
      }
    }
  }

  static bool Down() { return GetAsyncKeyState(1) < 0; }
  public static int ToneFromBgra(int bgra) {
    if (bgra < 0) return -1;
    int b = bgra & 255, g = (bgra >> 8) & 255, r = (bgra >> 16) & 255;
    return Math.Max(r, Math.Max(g, b)) < 64 ? 0 : Math.Min(r, Math.Min(g, b)) > 190 ? 1 : -1;
  }
  public static double? Percentile(double[] values, double p) {
    if (values == null || values.Length == 0) return null;
    var copy = (double[])values.Clone();
    Array.Sort(copy);
    int idx = Math.Max(0, Math.Min(copy.Length - 1, (int)Math.Ceiling(copy.Length * p) - 1));
    return copy[idx];
  }
  sealed class SubMsPacer : IDisposable {
    IntPtr timer;
    public SubMsPacer() {
      // CREATE_WAITABLE_TIMER_HIGH_RESOLUTION (0x2), TIMER_ALL_ACCESS (0x1F0003)
      timer = CreateWaitableTimerExW(IntPtr.Zero, null, 2, 0x001F0003);
    }
    public void PaceHalfMs() {
      if (timer != IntPtr.Zero) {
        long due = -5000; // 0.5 ms relative (100ns units)
        if (SetWaitableTimer(timer, ref due, 0, IntPtr.Zero, IntPtr.Zero, false)) {
          WaitForSingleObject(timer, 10);
          return;
        }
      }
      Thread.Sleep(1);
    }
    public void Dispose() {
      if (timer != IntPtr.Zero) {
        CloseHandle(timer);
        timer = IntPtr.Zero;
      }
    }
  }

  public static string LastBackend = "unknown";
  public static double[] MeasureProbeJitterMs(int iterations) {
    var deltas = new double[iterations];
    uint timerRes = timeBeginPeriod(1);
    try {
      using (var sampler = new AdaptivePixelSampler())
      using (var pacer = new SubMsPacer()) {
        // Warmup
        sampler.SampleCenter();
        var sw = Stopwatch.StartNew();
        for (int i = 0; i < iterations; i++) {
          sw.Restart();
          sampler.SampleCenter();
          if (sw.Elapsed.TotalMilliseconds < 0.5) pacer.PaceHalfMs();
          deltas[i] = sw.Elapsed.TotalMilliseconds;
        }
        LastBackend = sampler.Backend;
      }
      return deltas;
    } finally {
      if (timerRes == 0) timeEndPeriod(1);
    }
  }
  public static double[] Run(int n) {
    var result = new double[n];
    uint timerRes = timeBeginPeriod(1);
    try {
      using (var sampler = new AdaptivePixelSampler())
      using (var pacer = new SubMsPacer()) {
        var clock = Stopwatch.StartNew();
        int expected = ToneFromBgra(sampler.SampleCenter());
        if (expected < 0) throw new InvalidOperationException("Target missing at screen center");
        for (int i = 0; i < n; i++) {
          clock.Restart();
          while (Down()) { if (clock.ElapsedMilliseconds > 5000) throw new TimeoutException("Release mouse"); Thread.Sleep(1); }
          while (!Down()) { if (clock.ElapsedMilliseconds > 30000) throw new TimeoutException("No click"); Thread.Sleep(1); }
          clock.Restart();
          bool released = false;
          while (true) {
            long iterStart = Stopwatch.GetTimestamp();
            int tone = ToneFromBgra(sampler.SampleCenter());
            if (tone == 1 - expected) { result[i] = clock.Elapsed.TotalMilliseconds; expected = tone; break; }
            if (clock.ElapsedMilliseconds >= 3000) {
              result[i] = -1;
              // Stop on timeout. A late response cannot be paired with another click.
              Array.Resize(ref result, i + 1);
              LastBackend = sampler.Backend;
              return result;
            }
            if (!Down()) released = true;
            else if (released) throw new InvalidOperationException("Overlapping clicks, retry slower");
            double iterMs = (Stopwatch.GetTimestamp() - iterStart) * 1000.0 / Stopwatch.Frequency;
            if (iterMs < 0.5) pacer.PaceHalfMs();
          }
        }
        LastBackend = sampler.Backend;
        return result;
      }
    } finally {
      if (timerRes == 0) timeEndPeriod(1);
    }
  }
}
'@
}
if ($SelfTest) {
    $values = [double[]](1..20)
    if ([QlinkInteractionProbeV4]::Percentile($values,0.95) -ne 19 -or
        [QlinkInteractionProbeV4]::Percentile($values,0.50) -ne 10 -or
        $null -ne [QlinkInteractionProbeV4]::Percentile([double[]]@(), 0.50)) { throw 'Quantile test failed' }
    if ([QlinkInteractionProbeV4]::ToneFromBgra(0x00FFFFFF) -ne 1 -or
        [QlinkInteractionProbeV4]::ToneFromBgra(0x00000000) -ne 0 -or
        [QlinkInteractionProbeV4]::ToneFromBgra(0x00808080) -ne -1 -or
        [QlinkInteractionProbeV4]::ToneFromBgra(-1) -ne -1) { throw 'ToneFromBgra pure-white/sentinel test failed' }
    $jitter = [QlinkInteractionProbeV4]::MeasureProbeJitterMs(25)
    $jP50 = [math]::Round([QlinkInteractionProbeV4]::Percentile($jitter, 0.50), 2)
    $jP95 = [math]::Round([QlinkInteractionProbeV4]::Percentile($jitter, 0.95), 2)
    $backend = [QlinkInteractionProbeV4]::LastBackend
    Write-Output "PASS: local ${backend}+timeBeginPeriod(1) probe compiles, nearest-rank P50/P95 & pure-white sentinel verified (idle floor P50=${jP50}ms, P95=${jP95}ms). No input sampled."
    return
}
$jitterFloor = [QlinkInteractionProbeV4]::MeasureProbeJitterMs(30)
Write-Output "Focus full-screen Qlink on the primary display within 5 seconds. Click below the patch $Samples times, one at a time."
Start-Sleep -Seconds 5
$samplesMs = [QlinkInteractionProbeV4]::Run($Samples)
$valid = [double[]]@($samplesMs | Where-Object { $_ -ge 0 })
[pscustomobject]@{
    requested=$Samples
    observed=$valid.Length
    timeouts=$samplesMs.Length-$valid.Length
    backend=[QlinkInteractionProbeV4]::LastBackend
    p50_ms=[QlinkInteractionProbeV4]::Percentile($valid,0.50)
    p95_ms=[QlinkInteractionProbeV4]::Percentile($valid,0.95)
    probe_jitter_p50_ms=[math]::Round([QlinkInteractionProbeV4]::Percentile($jitterFloor,0.50),2)
    probe_jitter_p95_ms=[math]::Round([QlinkInteractionProbeV4]::Percentile($jitterFloor,0.95),2)
    samples_ms=$samplesMs
} | ConvertTo-Json -Compress
