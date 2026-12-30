#if os(macOS)
import AppKit
import AVFoundation
import SwiftUI

enum MacSettingsTab: String, CaseIterable, Identifiable {
    case general = "常规"
    case control = "操控与传输"
    case network = "网络与节点"

    var id: String { rawValue }
}

/// 1:1 macOS adaptation of Windows `apps/desktop/src/components/SettingsView.tsx`
/// (3 clean underlined tabs: 常规 / 操控与传输 / 网络与节点).
struct MacSettingsView: View {
    @ObservedObject var account: MacAccountStore
    @ObservedObject var hostManager: MacHostManager
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject private var updater = MacAppUpdater.shared
    let palette: QPalette

    @State private var tab: MacSettingsTab = .general
    @State private var hubEditText: String = ""

    // General state
    @State private var deviceNameDraft: String = ""
    @State private var showWolAssist: Bool = false
    @State private var localNics: [LocalNetworkInterface] = []
    @State private var legalDocKind: MacLoginView.LegalDocKind? = nil

    // Network Proxy & P2P Diag state
    @State private var proxyHostDraft: String = ""
    @State private var proxyPortDraft: String = ""
    @State private var proxyUserDraft: String = ""
    @State private var proxyPassDraft: String = ""
    @State private var testingProxy: Bool = false
    @State private var proxyTestReport: ProxyTestReport? = nil
    @State private var diagRunning: Bool = false
    @State private var diagReport: NetworkDiagReport? = nil
    @State private var diagError: String? = nil
    @State private var pureRelayBusy: Bool = false
    @State private var cfRelayBusy: Bool = false

    private var appVersion: String {
        (Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String) ?? "2.3.2"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            // Sticky Header + 3 Underlined Tabs
            VStack(alignment: .leading, spacing: 14) {
                Text("设置")
                    .font(.system(size: 22, weight: .bold))
                    .foregroundStyle(palette.textPrimary)

                HStack(spacing: 22) {
                    ForEach(MacSettingsTab.allCases) { t in
                        Button {
                            withAnimation(.easeOut(duration: 0.18)) { tab = t }
                        } label: {
                            VStack(spacing: 7) {
                                Text(t.rawValue)
                                    .font(.system(size: 13.5, weight: tab == t ? .semibold : .medium))
                                    .foregroundStyle(tab == t ? palette.accent : palette.textSecondary)
                                Rectangle()
                                    .fill(tab == t ? palette.accent : Color.clear)
                                    .frame(height: 2)
                                    .clipShape(Capsule())
                            }
                        }
                        .buttonStyle(.plain)
                    }
                    Spacer()
                }
            }
            .padding(.bottom, 2)
            .overlay(alignment: .bottom) {
                Rectangle().fill(palette.borderHairline).frame(height: 1)
            }

            ScrollView {
                VStack(spacing: 14) {
                    switch tab {
                    case .general:
                        generalTab
                    case .control:
                        controlTab
                    case .network:
                        networkTab
                    }
                }
                .padding(.top, 16)
                .padding(.bottom, 24)
            }
        }
        .onAppear {
            hubEditText = account.hubHttp
            deviceNameDraft = account.localDeviceName
            proxyHostDraft = account.proxyConfig.host
            proxyPortDraft = account.proxyConfig.port
            proxyUserDraft = account.proxyConfig.username
            proxyPassDraft = account.proxyConfig.password
            hostManager.refreshPermissions()
            localNics = QlinkBridge.getLocalMacAddresses()
        }
        .sheet(item: $legalDocKind) { item in
            MacLegalDocumentModal(
                kind: item == .terms ? .terms : .privacy,
                palette: palette,
                showAgreeButton: false,
                onClose: { legalDocKind = nil }
            )
        }
    }

    // MARK: - Tab 1: 常规

    private var generalTab: some View {
        VStack(spacing: 14) {
            // Startup, WoL & Power
            settingsCard {
                settingsRow(
                    title: "开机自动启动",
                    subtitle: hostManager.autostartStatus.displayLabel
                ) {
                    HStack(spacing: 8) {
                        if case .requiresApproval = hostManager.autostartStatus {
                            Button("前往登录项允许") {
                                hostManager.openSystemPrivacyPane(.loginItems)
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        }
                        Toggle("", isOn: Binding(
                            get: { hostManager.autostartStatus.isEnabled },
                            set: { enabled in
                                let st = hostManager.setAutostartEnabled(enabled)
                                switch st {
                                case .enabled:
                                    account.showToast("已开启开机自动启动")
                                case .requiresApproval:
                                    account.showToast("请在「系统设置 → 登录项」中手动允许 Qlink")
                                case .notRegistered:
                                    account.showToast("已关闭开机自动启动")
                                case .unavailable(let reason):
                                    account.showToast(reason)
                                }
                            }
                        ))
                        .toggleStyle(.switch)
                        .labelsHidden()
                    }
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(
                    title: "防止系统休眠",
                    subtitle: "通过 macOS IOPMAssertion 阻止主机休眠以维持远程在线"
                ) {
                    Toggle("", isOn: Binding(
                        get: { hostManager.preventSleepEnabled },
                        set: { enabled in
                            hostManager.setPreventSleep(enabled)
                            account.showToast(enabled ? "已开启防止系统休眠" : "已关闭防止系统休眠")
                        }
                    ))
                    .toggleStyle(.switch)
                    .labelsHidden()
                }

                Divider().overlay(palette.borderHairline)

                VStack(alignment: .leading, spacing: 8) {
                    settingsRow(
                        title: "远程唤醒 (WoL) 与网卡绑定",
                        subtitle: account.boundMacAddress.isEmpty ? "支持绑定物理网卡 MAC 用于离线远程开机" : "已绑定网卡 MAC：\(account.boundMacAddress)"
                    ) {
                        HStack(spacing: 8) {
                            Button(showWolAssist ? "收起网卡" : "选择网卡") {
                                localNics = QlinkBridge.getLocalMacAddresses()
                                withAnimation(.easeOut(duration: 0.18)) { showWolAssist.toggle() }
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)

                            Toggle("", isOn: $account.wolEnabled)
                                .toggleStyle(.switch)
                                .labelsHidden()
                                .onChange(of: account.wolEnabled) { enabled in
                                    if enabled && account.boundMacAddress.isEmpty {
                                        if let first = localNics.first(where: { $0.is_physical && !$0.mac.isEmpty }) ?? localNics.first(where: { !$0.mac.isEmpty }) {
                                            bindLocalMac(first.mac)
                                        }
                                    }
                                }
                        }
                    }

                    if showWolAssist {
                        VStack(alignment: .leading, spacing: 6) {
                            if localNics.isEmpty {
                                Text("未检测到可用物理网卡，请在网络连接后刷新重试。")
                                    .font(.system(size: 12))
                                    .foregroundStyle(palette.textTertiary)
                            } else {
                                ForEach(localNics) { nic in
                                    HStack(spacing: 8) {
                                        VStack(alignment: .leading, spacing: 1) {
                                            Text("\(nic.name)\(nic.is_physical ? "（物理网卡）" : "（虚拟网卡）")")
                                                .font(.system(size: 12.5, weight: .medium))
                                                .foregroundStyle(palette.textPrimary)
                                            Text(nic.ip.isEmpty ? "无 IPv4" : nic.ip)
                                                .font(.system(size: 11, design: .monospaced))
                                                .foregroundStyle(palette.textTertiary)
                                        }
                                        Spacer()
                                        Text(nic.mac)
                                            .font(.system(size: 11.5, design: .monospaced))
                                            .foregroundStyle(palette.textSecondary)
                                        Button("复制") {
                                            NSPasteboard.general.clearContents()
                                            NSPasteboard.general.setString(nic.mac, forType: .string)
                                            account.showToast("已复制 MAC \(nic.mac)")
                                        }
                                        .buttonStyle(.bordered)
                                        .controlSize(.mini)
                                        Button(account.boundMacAddress == nic.mac ? "已绑定" : "绑定") {
                                            bindLocalMac(nic.mac)
                                        }
                                        .buttonStyle(.borderedProminent)
                                        .controlSize(.mini)
                                    }
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 6)
                                    .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                }
                            }
                        }
                        .padding(.top, 4)
                    }
                }
            }

            // Interface, Device Name, Download Path & Close Behavior
            settingsCard {
                settingsRow(title: "本机设备名称", subtitle: "显示在设备列表与远程连接提示中的名称") {
                    HStack(spacing: 6) {
                        TextField("Mac", text: $deviceNameDraft)
                            .textFieldStyle(.roundedBorder)
                            .frame(width: 170)
                        Button("保存") {
                            let clean = deviceNameDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                            guard !clean.isEmpty else { return }
                            account.localDeviceName = clean
                            account.showToast("已更新本机名称")
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "外观主题", subtitle: "切换浅色、深色或跟随 macOS 系统外观") {
                    Picker("", selection: $account.themeMode) {
                        ForEach(QThemeMode.allCases, id: \.self) { m in
                            Text(m.label).tag(m)
                        }
                    }
                    .pickerStyle(.segmented)
                    .frame(width: 200)
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "关闭主窗口行为", subtitle: "点击窗口左上角红色关闭按钮时的默认行为") {
                    Picker("", selection: $account.closeAction) {
                        ForEach(MacCloseAction.allCases, id: \.self) { act in
                            Text(act.label).tag(act)
                        }
                    }
                    .labelsHidden()
                    .frame(width: 170)
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "默认下载目录", subtitle: account.defaultDownloadDir) {
                    HStack(spacing: 6) {
                        Button("选择文件夹...") {
                            pickDownloadDir()
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)

                        Button("打开") {
                            let fm = FileManager.default
                            try? fm.createDirectory(atPath: account.defaultDownloadDir, withIntermediateDirectories: true)
                            NSWorkspace.shared.open(URL(fileURLWithPath: account.defaultDownloadDir))
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "剪贴板自动识别", subtitle: "在「远程协助」页面自动识别剪贴板中的协助邀请") {
                    Toggle("", isOn: $account.autoClipboardDetect)
                        .toggleStyle(.switch)
                        .labelsHidden()
                }
            }

            // macOS TCC Permissions & Authorization Card
            settingsCard {
                HStack(spacing: 8) {
                    Text("macOS 系统权限状态与授权引导")
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(palette.textPrimary)
                    Spacer()
                    Button("刷新权限状态") {
                        hostManager.refreshPermissions()
                        account.showToast("已刷新 macOS 系统权限状态")
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.mini)

                    Button("重启 Qlink 生效") {
                        hostManager.relaunchApplication()
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.mini)
                }

                if hostManager.isAdHocSigned || !hostManager.runningBundlePath.hasPrefix("/Applications/") {
                    HStack(alignment: .top, spacing: 8) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .font(.system(size: 12.5))
                            .foregroundStyle(palette.orange)
                            .padding(.top, 1)
                        Text(
                            hostManager.isAdHocSigned
                                ? "当前使用临时 Ad-hoc 签名运行（非 Developer ID 签名），更新或重编译后 macOS 会使旧 TCC 权限失效；若授权异常，请在系统设置中移除旧条目并重新勾选 Qlink 后重启。"
                                : "当前运行路径为 \(hostManager.runningBundlePath)，建议固定从 /Applications/Qlink.app 启动以保证系统权限持续生效。"
                        )
                        .font(.system(size: 11.5))
                        .foregroundStyle(palette.textSecondary)
                        .fixedSize(horizontal: false, vertical: true)
                    }
                    .padding(10)
                    .background(palette.orangeSoft.opacity(0.65), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                } else if !hostManager.screenRecordingGranted || !hostManager.accessibilityGranted || !hostManager.inputMonitoringGranted {
                    HStack(alignment: .top, spacing: 8) {
                        Image(systemName: "info.circle.fill")
                            .font(.system(size: 12.5))
                            .foregroundStyle(palette.accent)
                            .padding(.top, 1)
                        Text("若更新版本后部分权限未生效，可在「系统设置 → 隐私与安全性」中取消勾选 Qlink 后重新勾选，再点击右上角「重启 Qlink 生效」。")
                            .font(.system(size: 11.5))
                            .foregroundStyle(palette.textSecondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .padding(10)
                    .background(palette.accentSoft.opacity(0.65), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                }

                if let fileWarn = hostManager.fileAccessWarning, !fileWarn.isEmpty {
                    HStack(alignment: .top, spacing: 8) {
                        Image(systemName: "folder.badge.questionmark")
                            .font(.system(size: 12.5))
                            .foregroundStyle(palette.orange)
                            .padding(.top, 1)
                        Text(fileWarn)
                            .font(.system(size: 11.5))
                            .foregroundStyle(palette.textSecondary)
                            .fixedSize(horizontal: false, vertical: true)
                        Spacer(minLength: 6)
                        Button("前往授权") {
                            hostManager.openSystemPrivacyPane(.filesAndFolders)
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.mini)
                        Button {
                            hostManager.clearFileAccessWarning()
                        } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 10.5, weight: .semibold))
                                .foregroundStyle(palette.textTertiary)
                        }
                        .buttonStyle(.plain)
                    }
                    .padding(10)
                    .background(palette.orangeSoft.opacity(0.65), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(
                    title: "屏幕录制权限（macOS 被控端）",
                    subtitle: "ScreenCaptureKit 采集所需 · 首次勾选后点击右上角「重启 Qlink 生效」"
                ) {
                    permissionBadgeOrButton(granted: hostManager.screenRecordingGranted, buttonLabel: "前往授权") {
                        hostManager.requestScreenRecordingPermission()
                    }
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(
                    title: "辅助功能权限（macOS 被控端）",
                    subtitle: "CGEvent 远程鼠标、滚轮与全键盘注入所需"
                ) {
                    permissionBadgeOrButton(granted: hostManager.accessibilityGranted, buttonLabel: "前往授权") {
                        hostManager.requestAccessibilityPermission()
                    }
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(
                    title: "输入监控权限（防窥屏本地退出）",
                    subtitle: "用于监听防窥屏全局本地退出快捷键（⌘⌥P），确保物理端随时可退出防窥幕布"
                ) {
                    permissionBadgeOrButton(granted: hostManager.inputMonitoringGranted, buttonLabel: "前往授权") {
                        hostManager.requestInputMonitoringPermission()
                    }
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(
                    title: "本地网络权限（局域网 P2P 直连）",
                    subtitle: "macOS 15+ 局域网设备发现与低延迟直连所需（系统不提供静默查询接口，可在设置中核验）"
                ) {
                    Button("前往系统设置") {
                        hostManager.openSystemPrivacyPane(.localNetwork)
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(
                    title: "麦克风权限",
                    subtitle: "远程语音对讲与麦克风透传所需"
                ) {
                    permissionBadgeOrButton(granted: hostManager.microphoneStatus == .authorized, buttonLabel: "前往授权") {
                        hostManager.requestMicrophonePermission()
                    }
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(
                    title: "自动化控制（System Events）",
                    subtitle: "响应远程关机、重启等系统级指令（点右侧按钮直接触发系统授权弹窗，无需在设置中手动添加）"
                ) {
                    if hostManager.automationStatus.isGranted {
                        Text("已授权")
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(palette.green)
                            .padding(.horizontal, 9)
                            .padding(.vertical, 3)
                            .background(palette.greenSoft, in: Capsule())
                    } else {
                        Button(hostManager.automationStatus == .denied ? "前往系统设置开启" : "弹窗请求授权") {
                            hostManager.requestAutomationPermission { status in
                                if status == .granted {
                                    account.showToast("自动化控制（System Events）已授权")
                                } else if status == .denied {
                                    account.showToast("请在系统设置「自动化」中勾选 Qlink → System Events")
                                }
                            }
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }
                }
            }

            // Version, Updates, Device ID, Legal, Reset
            settingsCard {
                settingsRow(
                    title: "版本通道与检查更新",
                    subtitle: updater.statusText.isEmpty ? "当前版本 v\(appVersion) · \(DevTelemetry.isDevChannel ? "内测通道 (Dev)" : "正式通道 (Release)")" : updater.statusText
                ) {
                    HStack(spacing: 8) {
                        QChannelBadge(palette: palette)
                        if let upd = updater.availableUpdate {
                            Button("立即更新 v\(upd.version)") {
                                updater.openUpdateSheet()
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.small)
                        }
                        Button(updater.checking ? "检查中..." : "检查更新") {
                            checkUpdates()
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                        .disabled(updater.checking)

                        Toggle("", isOn: $account.autoCheckUpdate)
                            .toggleStyle(.switch)
                            .labelsHidden()
                    }
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "本机永久设备标识", subtitle: "Ed25519 端到端加密身份，重装不丢失") {
                    HStack(spacing: 8) {
                        Text(hostManager.localDeviceId)
                            .font(.system(size: 12.5, design: .monospaced))
                            .foregroundStyle(palette.textSecondary)
                            .textSelection(.enabled)
                        Button("复制") {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(hostManager.localDeviceId, forType: .string)
                            account.showToast("已复制本机设备 ID")
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "用户协议与隐私政策", subtitle: QLegalDocs.domain) {
                    HStack(spacing: 8) {
                        Button("用户协议") { legalDocKind = .terms }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        Button("隐私政策") { legalDocKind = .privacy }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                    }
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "诊断日志", subtitle: "导出本机黑匣子日志包用于排障") {
                    Button("导出并在 Finder 显示") {
                        if let url = try? DevTelemetry.exportZipURL(sliceOnly: false) {
                            DevTelemetry.presentShareSheet(for: url)
                        } else {
                            account.showToast("暂无可导出的诊断日志")
                        }
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "恢复默认设置", subtitle: "重置画面、键鼠映射、代理及通道偏好为默认值") {
                    Button("恢复默认", role: .destructive) {
                        account.resetAllPreferences(hostManager: hostManager)
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
            }
        }
    }

    // MARK: - Tab 2: 操控与传输

    private var controlTab: some View {
        VStack(spacing: 14) {
            // Card 1: 画质与编码
            settingsCard {
                settingsRow(title: "默认画质档位", subtitle: "远控建立后自动应用该画质档位（窗口内仍可实时切换）") {
                    Picker("", selection: $account.defaultQualityPreset) {
                        Text("自动 智能").tag("自动")
                        Text("流畅 6M").tag("流畅")
                        Text("高清 14M").tag("高清")
                        Text("超清 24M").tag("超清")
                        Text("原画 40M").tag("原画")
                    }
                    .frame(width: 130)
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "VideoToolbox HEVC 硬编（被控端）", subtitle: "优先使用 H.265 硬件编码降低跨网码率占用") {
                    Toggle("", isOn: $hostManager.useHevcEncoder)
                        .toggleStyle(.switch)
                        .labelsHidden()
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "软件兼容编码兜底", subtitle: "强制关闭硬件加速编码，用于排除老旧显卡硬编异常") {
                    Toggle("", isOn: $account.softwareEncoder)
                        .toggleStyle(.switch)
                        .labelsHidden()
                        .onChange(of: account.softwareEncoder) { _ in
                            account.syncHostPolicyFlags(to: hostManager)
                        }
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "采集系统音频（被控端）", subtitle: "通过 ScreenCaptureKit 捕获 48kHz 立体声桌面音频（失败时自动降级纯视频）") {
                    Toggle("", isOn: $hostManager.captureSystemAudio)
                        .toggleStyle(.switch)
                        .labelsHidden()
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "默认采集帧率", subtitle: "ScreenCaptureKit 与 VideoToolbox 的目标采集帧率") {
                    Picker("", selection: $hostManager.targetFps) {
                        Text("30 FPS").tag(UInt32(30))
                        Text("60 FPS").tag(UInt32(60))
                        Text("120 FPS").tag(UInt32(120))
                        Text("144 FPS").tag(UInt32(144))
                    }
                    .frame(width: 120)
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "默认初始码率", subtitle: "RS-FEC 拥塞控制器会在此基础上随网络质量动态调节") {
                    Picker("", selection: $hostManager.targetBitrateKbps) {
                        Text("4 Mbps").tag(UInt32(4000))
                        Text("8 Mbps").tag(UInt32(8000))
                        Text("14 Mbps").tag(UInt32(14000))
                        Text("24 Mbps").tag(UInt32(24000))
                        Text("40 Mbps").tag(UInt32(40000))
                    }
                    .frame(width: 120)
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(
                    title: "虚拟显示器（VDD）策略",
                    subtitle: "控制 Windows 主机时完全支持扩展虚屏/独占熄屏；macOS 被控端受 DriverKit 限制暂不支持"
                ) {
                    Text("macOS 被控端受限")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(palette.orange)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(palette.orangeSoft, in: Capsule())
                }
            }

            // Card 2: 外设、隐私与音频（对齐 Windows 单开关设计）
            settingsCard {
                settingsRow(title: "控制时默认开启防窥屏", subtitle: "连接远端设备后自动启用防窥幕布保护隐私") {
                    Toggle("", isOn: $account.defaultPrivacyScreen)
                        .toggleStyle(.switch)
                        .labelsHidden()
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "控制时静音被控端", subtitle: "发起远控时自动静音远端主机扬声器（断开后恢复）") {
                    Toggle("", isOn: $account.muteHostOnControl)
                        .toggleStyle(.switch)
                        .labelsHidden()
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "远程麦克风透传", subtitle: "开启远控会话时自动推送本机麦克风至远端") {
                    Toggle("", isOn: $account.remoteMicDefault)
                        .toggleStyle(.switch)
                        .labelsHidden()
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(
                    title: "游戏手柄映射（控制 Windows）",
                    subtitle: "通过 macOS 原生 GameController 实时透传 Xbox / PS / Switch 手柄至 Windows 主机"
                ) {
                    Toggle("", isOn: $account.gamepadEnabled)
                        .toggleStyle(.switch)
                        .labelsHidden()
                }
            }

            // Card 3: 剪贴板同步（对齐 Windows 主开关 + 条件展开方向与敏感过滤）
            settingsCard {
                settingsRow(title: "双向剪贴板同步", subtitle: "在主控与被控设备之间自动同步文本剪贴板") {
                    Toggle("", isOn: Binding(
                        get: { account.bidirectionalClipboard },
                        set: { enabled in
                            account.bidirectionalClipboard = enabled
                            if enabled && account.clipboardDirection == "disabled" {
                                account.clipboardDirection = "bidirectional"
                            } else if !enabled {
                                account.clipboardDirection = "disabled"
                            }
                            account.syncHostPolicyFlags(to: hostManager)
                        }
                    ))
                    .toggleStyle(.switch)
                    .labelsHidden()
                }

                if account.bidirectionalClipboard {
                    Divider().overlay(palette.borderHairline)

                    settingsRow(title: "同步方向", subtitle: "限制剪贴板数据的传输流向并实时同步至本机被控端") {
                        Picker("", selection: $account.clipboardDirection) {
                            Text("双向").tag("bidirectional")
                            Text("仅发送").tag("send_only")
                            Text("仅接收").tag("receive_only")
                        }
                        .pickerStyle(.segmented)
                        .frame(width: 210)
                        .onChange(of: account.clipboardDirection) { _ in
                            account.syncHostPolicyFlags(to: hostManager)
                        }
                    }

                    Divider().overlay(palette.borderHairline)

                    settingsRow(title: "敏感内容拦截", subtitle: "自动拦截私钥、Token、银行卡号等敏感文本跨设备同步") {
                        Toggle("", isOn: $account.clipboardBlockSensitive)
                            .toggleStyle(.switch)
                            .labelsHidden()
                            .onChange(of: account.clipboardBlockSensitive) { _ in
                                account.syncHostPolicyFlags(to: hostManager)
                            }
                    }
                }
            }

            // Card 4: macOS 按键映射（与 MacVideoDisplayView / MacInputInjector 双向真接线）
            settingsCard {
                settingsRow(title: "macOS 按键映射（控制 Windows）", subtitle: "主控窗口按下方修饰键映射规则将 Command / Option / Control 映射为远端 Windows 键位") {
                    Toggle("", isOn: $account.mapCommandToCtrlDefault)
                        .toggleStyle(.switch)
                        .labelsHidden()
                }

                if account.mapCommandToCtrlDefault {
                    Divider().overlay(palette.borderHairline)

                    HStack {
                        Text("详细修饰键映射（控制 Windows 生效）")
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(palette.textSecondary)
                        Spacer()
                        Button("还原默认") {
                            account.macKeyMapping = MacKeyMappingConfig()
                            account.showToast("已还原 macOS 默认按键映射")
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.mini)
                    }

                    HStack(spacing: 12) {
                        keyMapPicker("Win 键 →", selection: $account.macKeyMapping.winKey)
                        keyMapPicker("Alt 键 →", selection: $account.macKeyMapping.altKey)
                        keyMapPicker("Ctrl 键 →", selection: $account.macKeyMapping.ctrlKey)
                    }
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(title: "被控端按键映射（接受 Windows 控制）", subtitle: "本机作为被控端时，将远端发来的 Ctrl 键映射为 macOS Command (⌘)") {
                    Toggle("", isOn: $hostManager.mapViewerCtrlToCommand)
                        .toggleStyle(.switch)
                        .labelsHidden()
                }
            }
        }
    }

    // MARK: - Tab 3: 网络与节点（严格对齐 Windows SettingsView 四级免费直连架构）

    private var networkTab: some View {
        let effectiveAllowRelay = account.hubHealth?.allow_pure_relay ?? account.allowPureRelayFromHub
        let effectiveAllowCfRelay = account.hubHealth?.allow_cf_relay ?? account.allowCfRelayFromHub
        return VStack(spacing: 14) {
            // Card 1: 四级免费直连与强制纯中转开关
            settingsCard {
                settingsRow(
                    title: "四级智能直连引擎（默认自动）",
                    subtitle: "按「局域网直连 → IPv6 直连 → IPv4 STUN/P2P（含自动中继辅助打洞并释放）→ 纯中转兜底」自动择优"
                ) {
                    Text("自动择优")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(palette.greenText)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 3)
                        .background(palette.greenSoft, in: Capsule())
                }

                Divider().overlay(palette.borderHairline)

                settingsRow(
                    title: "强制纯中转模式",
                    subtitle: effectiveAllowRelay
                        ? "默认关闭：连接时自动打洞，仅辅助提速并及时释放；开启后跳过 P2P 强制全程走服务器中转"
                        : "全网纯服务器中转当前维护中，连接将自动使用四级直连/打洞"
                ) {
                    HStack(spacing: 8) {
                        if !effectiveAllowRelay {
                            Text("中转服务维护中")
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(palette.orange)
                                .padding(.horizontal, 8)
                                .padding(.vertical, 3)
                                .background(palette.orangeSoft, in: Capsule())
                        }
                        Toggle("", isOn: Binding(
                            get: { effectiveAllowRelay && account.forcePureRelay },
                            set: { next in
                                if next && !effectiveAllowRelay {
                                    account.forcePureRelay = false
                                    account.showToast("中转服务维护中，暂不可用")
                                    return
                                }
                                account.forcePureRelay = next
                                account.showToast(next ? "已开启强制纯中转模式" : "已恢复自动四级直连优先")
                            }
                        ))
                        .toggleStyle(.switch)
                        .labelsHidden()
                        .disabled(!effectiveAllowRelay)
                    }
                }
            }

            if account.user?.isAdminAccount == true {
                VStack(alignment: .leading, spacing: 6) {
                    Text("管理员")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(palette.textTertiary)
                        .padding(.horizontal, 6)
                    settingsCard {
                        settingsRow(title: "阿里中转", subtitle: "关闭后仅保留打洞") {
                            Toggle("", isOn: Binding(
                                get: { effectiveAllowRelay },
                                set: { target in
                                    guard !pureRelayBusy else { return }
                                    pureRelayBusy = true
                                    Task {
                                        do {
                                            let res = try await HubAccountClient.setRelayPolicy(
                                                hubHttp: account.hubHttp,
                                                token: account.token,
                                                allowPureRelay: target
                                            )
                                            await MainActor.run {
                                                account.updateHubRelayPolicyCache(allowPureRelay: res.allow_pure_relay)
                                                pureRelayBusy = false
                                                account.showToast(res.allow_pure_relay ? "已开启阿里中转" : "已关闭阿里中转")
                                            }
                                        } catch {
                                            await MainActor.run {
                                                pureRelayBusy = false
                                                account.showToast(error.localizedDescription)
                                            }
                                        }
                                    }
                                }
                            ))
                            .toggleStyle(.switch)
                            .labelsHidden()
                            .disabled(pureRelayBusy)
                        }

                        Divider().overlay(palette.borderHairline)

                        settingsRow(title: "边缘中转", subtitle: "直连失败自动协助") {
                            Toggle("", isOn: Binding(
                                get: { effectiveAllowCfRelay },
                                set: { target in
                                    guard !cfRelayBusy else { return }
                                    cfRelayBusy = true
                                    Task {
                                        do {
                                            let res = try await HubAccountClient.setRelayPolicy(
                                                hubHttp: account.hubHttp,
                                                token: account.token,
                                                allowCfRelay: target
                                            )
                                            await MainActor.run {
                                                account.updateHubRelayPolicyCache(allowCfRelay: res.allow_cf_relay)
                                                cfRelayBusy = false
                                                account.showToast(res.allow_cf_relay ? "已开启边缘中转" : "已关闭边缘中转")
                                            }
                                        } catch {
                                            await MainActor.run {
                                                cfRelayBusy = false
                                                account.showToast(error.localizedDescription)
                                            }
                                        }
                                    }
                                }
                            ))
                            .toggleStyle(.switch)
                            .labelsHidden()
                            .disabled(cfRelayBusy)
                        }
                    }
                }
            }

            // Card 2: HTTP / SOCKS5 Proxy Configuration & Connectivity Test
            settingsCard {
                settingsRow(title: "网络代理配置 (HTTP / SOCKS5)", subtitle: "同步联动 QlinkCore 信令/中继通道与 HTTP 客户端") {
                    Picker("", selection: $account.proxyConfig.mode) {
                        ForEach(MacProxyMode.allCases, id: \.self) { m in
                            Text(m.label).tag(m)
                        }
                    }
                    .labelsHidden()
                    .frame(width: 140)
                    .onChange(of: account.proxyConfig.mode) { mode in
                        if mode == .none {
                            account.showToast("已关闭网络代理")
                        }
                    }
                }

                if account.proxyConfig.mode != .none {
                    VStack(spacing: 8) {
                        HStack(spacing: 8) {
                            TextField("代理地址（如 127.0.0.1）", text: $proxyHostDraft)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(size: 13, design: .monospaced))
                            TextField("端口（如 7890）", text: $proxyPortDraft)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(size: 13, design: .monospaced))
                                .frame(width: 110)
                        }
                        HStack(spacing: 8) {
                            TextField("用户名（可选）", text: $proxyUserDraft)
                                .textFieldStyle(.roundedBorder)
                            SecureField("密码（可选）", text: $proxyPassDraft)
                                .textFieldStyle(.roundedBorder)
                            Button(testingProxy ? "测试中..." : "测试代理") {
                                testProxy()
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                            .disabled(testingProxy)
                            Button("保存应用") {
                                saveProxy()
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.small)
                        }

                        if let rep = proxyTestReport {
                            HStack(spacing: 6) {
                                Image(systemName: rep.ok ? "checkmark.circle.fill" : "xmark.circle.fill")
                                    .foregroundStyle(rep.ok ? palette.green : palette.red)
                                Text("\(rep.detail) · 延迟 \(rep.latency_ms) ms (\(rep.scheme.uppercased()))")
                                    .font(.system(size: 12))
                                    .foregroundStyle(palette.textPrimary)
                                Spacer()
                            }
                            .padding(8)
                            .background(rep.ok ? palette.greenSoft : palette.redSoft, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                    }
                    .padding(12)
                    .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                }
            }

            // Card 3: P2P / NAT One-Click Diagnostics Panel + Diagnostic Export
            settingsCard {
                settingsRow(
                    title: "P2P / NAT 穿透一键诊断",
                    subtitle: diagReport.map { "\($0.nat_type) · \($0.p2p_verdict)" } ?? "探测 STUN 映射 IP、NAT 类型与 UDP 穿透能力"
                ) {
                    HStack(spacing: 8) {
                        if diagReport != nil {
                            Button("导出诊断包") {
                                exportNetworkDiagnosticReport()
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        }
                        Button(diagRunning ? "诊断中..." : "开始诊断") {
                            runDiagnostics()
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .disabled(diagRunning)
                    }
                }

                if let diagError {
                    Text(diagError)
                        .font(.system(size: 12))
                        .foregroundStyle(palette.red)
                }

                if let r = diagReport {
                    VStack(alignment: .leading, spacing: 10) {
                        LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible()), GridItem(.flexible())], spacing: 8) {
                            diagCell("NAT 类型", r.nat_type)
                            diagCell("UPnP 映射", r.upnp_mapped ?? "未启用/不可用")
                            diagCell("公网 IPv6", r.public_v6.first ?? "无")
                            diagCell("局域网 IPv4", r.lan_v4.first ?? "—")
                            diagCell("物理网关", r.physical_gateways.first ?? "—")
                            diagCell("穿透结论", r.p2p_verdict)
                        }

                        if !r.stun_results.isEmpty {
                            VStack(alignment: .leading, spacing: 4) {
                                Text("STUN 探测节点")
                                    .font(.system(size: 11.5, weight: .semibold))
                                    .foregroundStyle(palette.textSecondary)
                                ForEach(r.stun_results, id: \.server) { s in
                                    HStack {
                                        Text(s.server)
                                            .font(.system(size: 11.5, design: .monospaced))
                                            .foregroundStyle(palette.textSecondary)
                                        Spacer()
                                        Text("映射 \(s.mapped)")
                                            .font(.system(size: 11.5, design: .monospaced))
                                            .foregroundStyle(palette.textPrimary)
                                        Text(String(format: "%.1f ms", s.rtt_ms))
                                            .font(.system(size: 11.5, design: .monospaced))
                                            .foregroundStyle(palette.accent)
                                    }
                                }
                            }
                        }

                        if !r.recommendations.isEmpty {
                            Text("建议：\(r.recommendations.joined(separator: "；"))")
                                .font(.system(size: 12))
                                .foregroundStyle(palette.textSecondary)
                        }
                    }
                    .padding(12)
                    .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                }
            }

            // Card 4: Hub Server Health & Admin-Gated Node Config (matching Windows SettingsView)
            settingsCard {
                settingsRow(
                    title: "信令服务器状态",
                    subtitle: account.user?.isAdminAccount == true ? account.hubHttp : "官方加密加速节点"
                ) {
                    HStack(spacing: 8) {
                        if let h = account.hubHealth {
                            Text("正常 · \(h.latencyMs) ms · 在线主机 \(h.online_hosts ?? 0)")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(palette.greenText)
                        } else {
                            Text("未检测")
                                .font(.system(size: 12))
                                .foregroundStyle(palette.textTertiary)
                        }
                        Button("测速") {
                            Task { await account.checkHubHealth() }
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }
                }

                Divider().overlay(palette.borderHairline)

                if account.user?.isAdminAccount == true {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("节点配置（管理员）")
                            .font(.system(size: 13.5, weight: .medium))
                            .foregroundStyle(palette.textPrimary)
                        HStack(spacing: 8) {
                            TextField("https://8.156.41.13", text: $hubEditText)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(size: 13, design: .monospaced))
                            Button("恢复默认") {
                                hubEditText = HubAccountClient.defaultHubHttp
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                            Button("应用节点") {
                                let check = qValidateHubHttpUrl(hubEditText)
                                guard check.ok else {
                                    account.showToast(check.error ?? "节点地址无效")
                                    return
                                }
                                account.hubHttp = check.value
                                Task { await account.checkHubHealth() }
                                account.showToast("已更新服务器节点")
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.small)
                        }
                    }
                    .padding(.vertical, 4)
                } else {
                    settingsRow(title: "连接节点", subtitle: "自动调度至官方低延迟加密信令与 STUN 集群") {
                        Text("官方加密加速节点")
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(palette.accent)
                            .padding(.horizontal, 9)
                            .padding(.vertical, 3)
                            .background(palette.accentSoft, in: Capsule())
                    }
                }
            }
        }
    }

    // MARK: - Helpers & Actions

    private func permissionBadgeOrButton(granted: Bool, buttonLabel: String, action: @escaping () -> Void) -> some View {
        Group {
            if granted {
                Text("已授权")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(palette.greenText)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 4)
                    .background(palette.greenSoft, in: Capsule())
            } else {
                Button(buttonLabel, action: action)
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
            }
        }
    }

    private func keyMapPicker(_ label: String, selection: Binding<MacModifierTarget>) -> some View {
        HStack(spacing: 4) {
            Text(label)
                .font(.system(size: 12))
                .foregroundStyle(palette.textSecondary)
            Picker("", selection: selection) {
                ForEach(MacModifierTarget.allCases, id: \.self) { opt in
                    Text(opt.label).tag(opt)
                }
            }
            .labelsHidden()
        }
        .frame(maxWidth: .infinity)
    }

    private func diagCell(_ title: String, _ value: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title)
                .font(.system(size: 10.5))
                .foregroundStyle(palette.textTertiary)
            Text(value)
                .font(.system(size: 12, weight: .semibold, design: .monospaced))
                .foregroundStyle(palette.textPrimary)
                .lineLimit(1)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(8)
        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    private func bindLocalMac(_ mac: String) {
        let check = qValidateMacAddress(mac)
        guard check.ok, !check.value.isEmpty else {
            account.showToast("网卡 MAC 地址无效")
            return
        }
        account.boundMacAddress = check.value
        account.wolEnabled = true
        if !account.token.isEmpty, !hostManager.localDeviceId.isEmpty {
            Task {
                try? await HubAccountClient.updateDevice(
                    hubHttp: account.hubHttp,
                    token: account.token,
                    deviceId: hostManager.localDeviceId,
                    macAddress: check.value
                )
                await MainActor.run {
                    account.showToast("已绑定物理网卡 MAC：\(check.value)")
                }
            }
        } else {
            account.showToast("已绑定本机 MAC：\(check.value)")
        }
    }

    private func pickDownloadDir() {
        let panel = NSOpenPanel()
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true
        panel.allowsMultipleSelection = false
        if panel.runModal() == .OK, let url = panel.url {
            account.defaultDownloadDir = url.path
            account.showToast("已更新默认下载目录")
        }
    }

    private func checkUpdates() {
        Task {
            await updater.checkForUpdate(account: account, manual: true)
        }
    }

    private func buildCandidateProxyConfig() -> MacProxyConfig? {
        let host = proxyHostDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        let portStr = proxyPortDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !host.isEmpty, let port = UInt16(portStr), port > 0 else {
            account.showToast("请输入有效的代理主机与端口")
            return nil
        }
        return MacProxyConfig(
            mode: account.proxyConfig.mode == .none ? .http : account.proxyConfig.mode,
            host: host,
            port: "\(port)",
            username: proxyUserDraft.trimmingCharacters(in: .whitespacesAndNewlines),
            password: proxyPassDraft
        )
    }

    private func saveProxy() {
        guard let cfg = buildCandidateProxyConfig() else { return }
        account.proxyConfig = cfg
        account.showToast("已保存并应用 \(cfg.mode.label)")
    }

    private func testProxy() {
        guard let cfg = buildCandidateProxyConfig(), let proxyUrl = cfg.proxyUrl else { return }
        testingProxy = true
        proxyTestReport = nil
        let targetWs = HubAccountClient.httpToWs(account.hubHttp)
        Task {
            do {
                let report = try await bridge.testProxyConnection(proxyUrl: proxyUrl, targetWsUrl: targetWs)
                await MainActor.run {
                    testingProxy = false
                    proxyTestReport = report
                    account.showToast(report.ok ? "代理连通性正常 (\(report.latency_ms) ms)" : report.detail)
                }
            } catch {
                await MainActor.run {
                    testingProxy = false
                    proxyTestReport = ProxyTestReport(ok: false, latency_ms: 0, scheme: cfg.mode.rawValue, proxy: proxyUrl, target: targetWs, detail: error.localizedDescription)
                }
            }
        }
    }

    private func exportNetworkDiagnosticReport() {
        guard let report = diagReport else { return }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        guard let data = try? encoder.encode(report) else {
            account.showToast("诊断报告序列化失败")
            return
        }
        let panel = NSSavePanel()
        let df = DateFormatter()
        df.dateFormat = "yyyyMMdd-HHmmss"
        panel.nameFieldStringValue = "qlink-net-diag-\(df.string(from: Date())).json"
        panel.canCreateDirectories = true
        if panel.runModal() == .OK, let url = panel.url {
            do {
                try data.write(to: url, options: .atomic)
                NSWorkspace.shared.activateFileViewerSelecting([url])
                account.showToast("已导出网络诊断包")
            } catch {
                account.showToast("导出失败：\(error.localizedDescription)")
            }
        }
    }

    private func runDiagnostics() {
        diagRunning = true
        diagError = nil
        let hubWs = HubAccountClient.httpToWs(account.hubHttp)
        Task {
            do {
                let report = try await bridge.runNetworkDiagnostics(hubUrl: hubWs)
                await MainActor.run {
                    diagRunning = false
                    diagReport = report
                    account.showToast("P2P / NAT 网络诊断完成")
                }
            } catch {
                await MainActor.run {
                    diagRunning = false
                    diagError = error.localizedDescription
                }
            }
        }
    }

    private func settingsCard<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            content()
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .strokeBorder(palette.borderCard, lineWidth: 1)
        )
    }

    private func settingsRow<Control: View>(
        title: String,
        subtitle: String,
        @ViewBuilder control: () -> Control
    ) -> some View {
        HStack(spacing: 14) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(.system(size: 13.5, weight: .medium))
                    .foregroundStyle(palette.textPrimary)
                Text(subtitle)
                    .font(.system(size: 12))
                    .foregroundStyle(palette.textSecondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer()
            control()
        }
        .padding(.vertical, 2)
    }
}
#endif
