# QlinkSuperDisplay — UMDF 2.0 + IddCx 虚拟超级屏驱动

专为 Qlink 零拷贝采集编码管线设计的轻量用户态间接显示驱动（UMDF 2.0 + IddCx 1.4/1.6+）。

## 核心特性
- **显式绑定硬编 GPU LUID**：通过 `IddCxAdapterSetRenderAdapter` 锁定至 Qlink `GpuLuidSelector` 选出的最优硬编显卡（NVENC / QSV / AMF），避免跨卡 PCIe 拷贝与 WARP 降级。
- **Zero-Overhead GPU-Only Sink**：`SwapChainProcessor` 零 CPU 读回、零 Staging 拷贝，高分辨率 Waitable Timer VSync 锁相。
- **句柄绑定崩溃自毁**：每个虚拟屏槽位绑定 `WDFFILEOBJECT`，`qlink-host-win.exe` 退出或意外崩溃时内核触发 `EvtFileClose` 立即拔除虚拟屏，杜绝黑屏锁死。
- **动态 EDID 1.4 注入**：支持 `640×480` ~ `7680×4320`、`30` ~ `240Hz`（单机上限 4 块）。
- **日常零 UAC**：INF SDDL 授权 `SYSTEM`、管理员及交互式本地用户访问，仅安装阶段需一次提权。

## 编译与签名（需 Visual Studio 2022 + WDK）
1. 编译：
   ```powershell
   .\scripts\build-vdd-driver.ps1 -Configuration Release
   ```
2. 正式发布签名：使用 EV 代码签名证书签名后提交 Microsoft Partner Center **Attestation Signing**（UMDF 驱动无需完整 HLK 即可通过 Attestation 签名以支持 Secure Boot）。
3. 安装 / 卸载：
   ```powershell
   .\scripts\install-vdd-driver.ps1
   .\scripts\install-vdd-driver.ps1 -Uninstall
   ```
