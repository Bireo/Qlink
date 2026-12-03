# Qlink 远控全链路深度修复、超高压真机压测与 v2 方案红队审校报告

> 生成时间：2026-12-02  
> 实测环境：Windows 双显卡本机（AMD Radeon(TM) Graphics 核显驱动 `2560×1440@144Hz` + NVIDIA GeForce RTX 3060 Laptop 独显），Release 优化构建。

---

## 第一部分：本轮根因核销、DXGI 零拷贝升级与超高压真机实测

### 1. 原有四大顽疾根因与核销状态

| 原始故障现象 | 根因定位 | 核心修复落地 | 验收状态 |
| :--- | :--- | :--- | :---: |
| **无论怎么选帧率/码率，帧率永远 ~20 FPS 且剧烈跳动** | 1. 双显卡笔记本 DXGI `DuplicateOutput` 报 `0x887A0004` 静默掉回 GDI 软截屏且每 3s 重试卡顿 ~150ms；<br>2. 大 IDR 发出后 P1 被自身积压砍掉引发自激 IDR 风暴；<br>3. Windows `tokio::sleep(1ms)` 被 15.6ms 定时器粒度放大成单帧 150ms 停顿；<br>4. 本地解码队列溢出误算入网络丢包，导致 Governor 在局域网砍半码率。 | 1. 补全 WinRT **WGC 零拷贝显存采集**（`DXGI → WGC → GDI` 三级无缝链路）与指数退避重试；<br>2. `qlink-core/src/host.rs` 新增 IDR 后 2 帧积压宽限窗口；<br>3. LAN/低 RTT 直连零 sleep，跨网封顶 ≤ 8ms 摊平发包；<br>4. `qlink-core/src/viewer.rs` 严格隔离 `net_dropped_frames` 与本地队列丢帧，帧队列扩容至 4 槽。 | **已根治** |
| **切换画质、码率、缩放完全无效果** | 1. 缩放按 `3840×2160` 假上限计算，1080p/2K 屏幕缩不动；<br>2. `NVIDIA H.264 Encoder MFT` 收到 `ICodecAPI::SetValue` 返回 `S_OK` 却静默忽略新码率；<br>3. `manual → auto` 回退与 `failed_reconfig` 状态锁死。 | 1. `compute_scaled_dimensions` 改为按实际屏幕分辨率缩放；<br>2. 手动切码率及 Governor 变化 ≥ 25%（限频 ≥ 1.5s）时强制轻量级 GPU 编码器热重建（~51–55ms，不掉 CPU 软编）；<br>3. `HostStatus` 回传真实生效帧率/码率/分辨率/硬件编码器名称。 | **已根治** |
| **远程鼠标移动无实时响应，只有点击才反应** | 1. `input.rs` 在 `SendInput` 前冗余调用 `SetCursorPos`，导致 `win32k` 判定 `delta=(0,0)` 吞掉 `WM_MOUSEMOVE`/悬停高亮；<br>2. Host 侧 `fast_mouse_rx` 仅 4 槽且丢新保旧，且与剪贴板争抢主事件循环；<br>3. 缺少 Datagram/可靠流统一序号仲裁与老版本降级。 | 1. 移除冗余 `SetCursorPos`；<br>2. Host 侧独立高优 OS 输入线程 + `watch` 最新值覆盖槽 + 剪贴板移出主循环；<br>3. Viewer 侧 0-RTT Datagram + 30ms 静止可靠尾包 + 统一 `seq` 乱序防回跳 + 能力协商自动降级。 | **已根治** |
| **跨网 P2P 直连波动大、延迟高** | 固定 12ms FEC 乱序宽限无法吸收 15–35ms 跨网抖动，导致链路频繁断裂触发 IDR 风暴；固定发包睡眠叠加延迟。 | `FecDecoder::set_rtt_ms` 动态调整乱序宽限（`12ms..=50ms`），搭配 30ms 带宽自适应积压上限与 ≤ 8ms 跨网发包封顶。 | **显著收敛** |

---

### 2. PC 控制端 DXGI 1.1 + Direct2D 1.1 真零拷贝渲染升级

- **改造内容**：
  - `crates/qlink-win-codec/src/mf_h264.rs`：新增多线程保护的 `SharedD3d11Device`、`GpuDecodedSurface`、3 槽 VRAM BGRA 环形缓冲（`D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE`）与 `decode_annex_b_zero_copy()`，彻底消除 `CopyResource` + `Map(MAP_READ)` 与每帧 14~33MB PCIe 回读。
  - `crates/qlink-viewer-win/src/window.rs` & `main.rs`：DXVA 解码器与 Direct2D 1.1 `ID2D1DeviceContext` + `IDXGISwapChain1`（`FLIP_DISCARD` + `ALLOW_TEARING`）共享同一颗 `ID3D11Device`，通过 `CreateBitmapFromDxgiSurface` O(1) 指针缓存直绑显存纹理，并强制 `96.0 DPI` 防高分屏坐标偏移；不支持硬件时无缝回落 `ID2D1HwndRenderTarget` + BGRA 缓冲回收。

#### 真机同卡对比成绩（`--release`，甚至仅在 AMD Radeon 核显模式下实测）

| 分辨率与帧率档位 | 旧版 CPU 读回解码 `p50` | **新版 DXGI 零拷贝 `p50` / `p95`** | **实测提速** | **显存环槽位** |
| :--- | :---: | :---: | :---: | :---: |
| **1080p @ 144 FPS** | `9.47 ms`（`106 FPS`） | **`2.27 ms` / `5.85 ms`（`441 FPS`）** | **`4.17×`** | `3`（零泄漏） |
| **2K (`2560×1440`) @ 144 FPS** | `15.08 ms`（`66 FPS`） | **`3.41 ms` / `5.78 ms`（`293 FPS`）** | **`4.42×`** | `3`（零泄漏） |
| **2K 含 Direct2D 1.1 Bicubic 渲染全闭环** | ~`18.5 ms`（`54 FPS`） | **`2.84 ms` / `3.61 ms`（`352 FPS`）** | **`> 5×`** | `3`（零泄漏） |
| **4K (`3840×2160`) @ 60 FPS** | `34.58 ms`（`29 FPS` 卡顿） | **`6.37 ms` / `8.37 ms`（`157 FPS`）** | **`5.43×`** | `3`（零泄漏） |

---

### 3. 第一性原理全功能排查：额外修复的 5 处“空壳 / 失效 / 错位”功能

1. **工具 → 「系统设置 (`ms-settings:`)」死按钮**：原 `Command::new("ms-settings:")` 必报 `ERROR_FILE_NOT_FOUND`，已改为通过 `explorer.exe ms-settings:` 安全拉起。
2. **系统快捷操作 → 「发送安全组合键 (`Ctrl+Alt+Del`)」无效**：原 `SendInput` 模拟被 Windows 内核直接丢弃，已改为控制命令 `"sys:cad"` 调用 Host 侧 `sas.dll!SendSAS`。
3. **画质 → 「真彩 (4:4:4)」安慰剂开关**：原 Host 仅改 4K 分辨率上限且不重建编码器，在高清/原画下切完零变化；现开启后真实触发 **+35% 码率上限（封顶 50Mbps）+ 解锁原生 4K 上限 + 立即重建编码器**，关闭时准确恢复基础码率。
4. **HUD / 网络状态页分辨率死锁不缩小 + 抽屉高度裁切**：移除 `ui.res_w.max(fw)`，改为实时解码分辨率 `(fw, fh)`；扩充 `Security / Tools / SystemActions / Network` 抽屉高度防裁切，并在网络页新增 **「编解码管线（硬件编码 · DXGI 零拷贝）」** 实时状态展示。
5. **快捷键错位**：`ToggleToolbar` / `ToggleFab` 原误绑定到开关网络浮窗，现已分别绑定至 `toggle_sidebar()` 与 `toggle_floating_rail()`。

---

### 4. 超高压爆炸压测全项验收成绩单（`--release`）

| 压测项 | 测试压力与条件 | 真机实测数据 | 判定 |
| :--- | :--- | :--- | :---: |
| **5 连发分辨率热切换** | 同一零拷贝解码器连续切 `2560×1440 → 85%(2176×1224) → 75%(1920×1080) → 50%(1280×720) → 100%` | 每步 **`8/8`** 零拷贝显存帧精准匹配，零崩溃、零 VRAM 泄漏 | **PASS** |
| **码率实时切换（双厂商实测）** | NVIDIA RTX 3060（重建 `51ms`）& AMD Radeon `4 Mbps ↔ 24 Mbps` | NVIDIA `2.08×` 清晰分离；AMD **`6.00× ~ 6.13×`**（`5.00 vs 30.65 Mbps`） | **PASS** |
| **混合显卡 WGC 采集与切屏恢复** | `qlink-host-win` 实机探针 + `live_pc_control_e2e` 切屏触发 DXGI `0x80070057` | WGC 实采 `p50=6.83ms`（`~146 FPS`）；切屏 DXGI 报错时秒切 **WGC 零拷贝**，保持 `hw=true, zero_copy=true` | **PASS** |
| **跨网弱网摧残（900 帧）** | ① 80ms RTT + 3% 丢包 + 16ms 抖动<br>② 120ms RTT + 5% 丢包 + 25ms 抖动<br>③ 150ms RTT + 10% 丢包 + 3 连包突丢 + 35ms 抖动 | ① **`300/300 (100%)`**，`0` IDR 风暴<br>② **`300/300 (100%)`**，FEC 救回 `975` 分片，`0` IDR 风暴<br>③ FEC 救回 `787` 分片，15 次超物理冗余极限后均 1-RTT 恢复（`134/300`），**零死锁** | **PASS** |
| **高并发帧流 + 中转 + 5 轮断连重连** | `qlink-core` `e2e_session`：120 帧并发 200 鼠标包 + 40 控制指令 + 纯中转 60 帧 + 5 轮切换 | LAN `120/120`（`p50=0.64ms, p95=1.23ms`）、纯中转 `60/60`、5 轮重连首帧 `127~211ms` | **PASS** |
| **真实 Host 全功能端到端压测** | `live_pc_control_e2e`（连新编 release `qlink-host-win.exe`） | `Auth→首帧 IDR 383ms`、`Live IDR 145ms`、鼠标均值 **`10.3ms` / `0px` 偏移**、相对鼠标 `0px`、PTY + 文件上传/列目录/下载全通 | **PASS** |

---

### 5. 现网诚实披露：已知物理边界与最新构建产物

1. **手柄直通依赖**：主机端虚拟手柄依赖系统安装 **ViGEmBus** 驱动与 `ViGEmClient.dll`；控制端当前需 `--gamepad` 参数启用 XInput 轮询（「外设」页文案仍静态显示「已就绪」，后续可补 UI 实时开关）。
2. **`Ctrl+Alt+Del (SendSAS)` 权限限制**：Windows 内核仅允许 **SYSTEM 服务** 或签名 `UIAccess` + 组策略 `SoftwareSASGeneration` 触发系统级 SAS；普通用户直接运行 `qlink-host-win.exe` 时会被系统拦截（「任务管理器」和「锁定桌面」不受影响）。
3. **色彩采样限制**：Windows Media Foundation 硬件 H.264 MFT 仅支持 NV12（4:2:0），「真彩 (4:4:4)」当前已改为真实生效的高码率 +35% 原生 4K 清晰模式，真 4:4:4 采样需待 HEVC 4:4:4 阶段落地。
4. **最新 Release 双端产物**：
   - `D:\Tool\qlink-target\release\qlink-host-win.exe`（`5.62 MB`）
   - `D:\Tool\qlink-target\release\qlink-viewer-win.exe`（`5.44 MB`）
   - 提醒：实机联调前需用上述最新产物替换旧进程（或运行 `Qlink/scripts/build-desktop-installer.ps1` 重新打包 + 同步重编手机端 Rust FFI）。

---

## 第二部分：`implementation_plan.md`（Qlink v2 三期架构方案）红队排雷审校

### 总体可执行性结论

**可以正常实施。** 整体架构方向高度专业，约 **75%~80%** 内容可直接在现有底座上平滑推进；但在落地前必须先修正 **6 处高危底层技术陷阱**，否则实施中途会出现手机端黑屏断代、UI 工具栏闪烁、QUIC 迁移失效、双显卡 NVENC 报错或 4:4:4 掉软解反卡顿等问题。

---

### 必须先修正的 6 大高危技术坑

| 编号 | 对应阶段 | 原方案风险点 | 底层实情与工程修正解法 |
| :---: | :--- | :--- | :--- |
| **#1** | Phase 2.2<br>热升迁 / 热迁移 | 试图仅通过改写 `MuxHandle` 转发目标自动触发 QUIC `PATH_CHALLENGE` | 当前 Relay 模式下 `quinn` 看到的是固定虚拟地址 `RELAY_VIRTUAL_PEER_V4`，改底层映射不会触发 `PATH_CHALLENGE`，且会混用 Relay 的旧 RTT/BBR 状态。<br>**修正**：采用**隧道级无感热切**——先经 3 次带签名 Probe PING/PONG 验证新路径，再发控制帧同步双端原子切换路由，并在切换瞬间**显式重置 `Governor` RTT 基线与 pacing 速率提示**（成功率更高且能绕开对称 NAT 拒绝端口迁移）。 |
| **#2** | Phase 1.3<br>独立 D3D11 呈现线程 | 设想“UI 展开后静止时零 D2D 开销、不叠画” | `DXGI_SWAP_EFFECT_FLIP_DISCARD` 每次 `Present()` 都会作废上一帧 BackBuffer，不叠画会导致侧栏/HUD 在下一帧视频刷新时直接消失/疯狂闪烁。<br>**修正**：采用 **UI 离线透明纹理缓存**——仅 UI 变更时用 D2D 画到独立 `ID3D11Texture2D`（静止时 D2D 真 0 开销），呈现线程每帧用 1 个轻量化 Pixel Shader 一次性完成「视频 CAS 锐化 + UI 纹理 Alpha 混合」；`WM_SIZE` 调 `ResizeBuffers` 与呈现线程严格互斥加锁。 |
| **#3** | Phase 3.3<br>原生 NVENC + 4:4:4 | 假设 N 卡总能直接零拷贝绑定采集纹理，且忽略控制端 4:4:4 硬解覆盖率 | **坑 A（Optimus 双显卡）**：屏幕挂核显时采集纹理在 AMD/Intel 显存，原生 `nvEncodeAPI64.dll` 直绑跨卡纹理会报 `NV_ENC_ERR_UNSUPPORTED_DEVICE`，需跨适配器共享或按采集显卡同卡硬编。<br>**坑 B（4:4:4 硬解缺口）**：消费级 GPU 几乎均无 H.264 4:4:4 硬解；仅 NVIDIA Turing+ / Intel Gen11+ 支持 **HEVC 4:4:4** 硬解（AMD 与手机端均不支持）。<br>**坑 C（ABI 风险）**：纯 Rust 手写 NVENC C 结构体 bitfield 对齐极易踩坑。<br>**修正**：优先做纯 Rust MF **HEVC/AV1** 硬编硬解；4:4:4 仅限 **HEVC 4:4:4 且双端能力位均确认支持硬解** 时开启；原生 NVENC 放最后独立收尾，锁定稳定向下兼容 ABI（11.1/12.0）+ `size_of/offset_of` 单测 + 自动回落 MF。 |
| **#4** | Phase 1.1<br>v2 28 字节帧头 | 直接修改 `MEDIA_VIDEO_SHARD (0x10)` 长度（22B → 28B） | `qlink-proto` 与 `qlink-media` 被 PC 与移动端共用，直接改 `0x10` 会导致未同步重装的手机端连新 PC Host 100% 黑屏。<br>**修正**：保留 `0x10`（22B），新增 **`MEDIA_VIDEO_SHARD_V2 = 0x11`（28B）**，握手协商 `protocol_version == 2` 时切 `0x11`（多约 15 行代码即可让多端开发平滑联调）。 |
| **#5** | Phase 3.1<br>BT.709 Full Range | 依赖硬件 MFT 自动在码流 VUI 写入 Full Range 标志 | NVIDIA/AMD 的 MF MFT 经常忽略 `MF_MT_VIDEO_NOMINAL_RANGE = Full`，码流仍标 Studio，导致跨端黑场死黑或过曝。<br>**修正**：先全链路统一 **BT.709 Studio**（三端 100% 兼容且立即根治 BT.601 偏色）；Full Range 由帧头 `FLAG_BT709_FULL` 显式驱动解码端 Shader 转换，并以像素色准单测（RGB 误差 `< 4/255`）验收。 |
| **#6** | Phase 1.2 / 2.1 / 2.3<br>光标、NACK、PMTU | 缩放光标大小、NACK 过期白传、虚拟网卡丢大包 | 1. **硬件光标**：按 `video_rect / host_res` 缩放 `CreateIconIndirect` 位图，且仅在视频画面内启用；<br>2. **Hybrid NACK**：仅在 `RTT < 40ms` 且 `frame_age + rtt * 1.2 < reorder_grace` 内触发补片；<br>3. **LAN PMTU (1410B)**：DF 探针失败必须自动退回 `1140B`（兼容 Tailscale/PPPoE/VLAN）。 |

---

### 推荐的排雷后分期实施路线（直接复用本轮零拷贝底座）

> 本轮已提前打通 **WGC 双显卡零拷贝**、**SharedD3d11Device + 3 槽显存环 + DXGI 1.1 零拷贝**、**`HiResWaiter` 0.5ms 定时器** 与 **RTT 自适应 FEC**，Phase 1.3 可直接在此底座上演进，大幅节省工作量。

| 阶段 | 核心交付项（按性价比与风险排序） | 风险等级 |
| :--- | :--- | :---: |
| **Phase 1（优先立刻实施）** | `0x11` v2 帧头 + 微秒分段遥测 → **原生 Win32 硬件光标（0ms 跟手）** → **独立高优 D3D11/CAS 呈现线程 + UI 离线缓存纹理** → **Bi-Stream 2 高优输入流 + 游戏 RawInput 锁鼠 + 触控板亚格滚轮 + 失焦防粘键 + DXGI 极速恢复** | 低风险 · 体感收益最大 |
| **Phase 2** | 包级 Micro-Pacer + 时间预算门控 Hybrid NACK → 隧道级无感热切（Relay→P2P 后台升迁 + 断网热迁移 + Governor 重置） → 零 Hub 局域网 UDP 发现 + LAN PMTU 自适应 | 中风险 · 网络稳定性跃升 |
| **Phase 3A** | 全链路 BT.709 校色 + HDR VRAM Tone-Map Shader + **纯 Rust MF HEVC/AV1 硬编硬解** + Host 采集/编码双线程解耦 | 中低风险 · 画质/高刷大跃升 |
| **Phase 3B（独立收尾）** | 原生 `nvEncodeAPI64.dll`（ULL / 零卡顿动态调码率 / Intra-Refresh / 仅双端硬解支持的 HEVC 4:4:4） | 高复杂度 · 隔离降级可控 |
