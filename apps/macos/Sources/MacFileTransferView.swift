#if os(macOS)
import AppKit
import SwiftUI
import UniformTypeIdentifiers

/// 1:1 macOS adaptation of Windows `apps/desktop/src/components/FileTransferView.tsx`:
/// - Top target-device capsule switcher + drag-and-drop upload banner
/// - Dual-pane Finder split: Left = Local Mac filesystem (Desktop/Downloads/Documents/Home/Root + checkboxes + drag-drop),
///   Right = Remote Device (pure-P2P QUIC `upload/download` for all targets; directory control via QUIC on desktop or lightweight Hub metadata `/api/mobile-files/{list,mkdir,delete}` on mobile)
/// - Bottom transfer activity log strip with progress bar, speed, pause/resume/cancel
struct MacFileTransferView: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject private var telemetryStore: QlinkTelemetryStore
    @State private var viewToolsReceipt: ToolRequestReceipt
    var account: MacAccountStore?
    var hostManager: MacHostManager? = nil
    let palette: QPalette
    let hubWsUrlOverride: String?
    let initialDeviceId: String
    var forceRelayOverride: Bool?
    var isCompactDrawer: Bool = false

    @State private var selectedDeviceId: String = ""

    // Local Pane state
    @State private var localDir: String = ""
    @State private var localInput: String = ""
    @State private var localEntries: [RemoteDirEntry] = []
    @State private var localSelectedNames: Set<String> = []
    @State private var localLoading: Bool = false
    @State private var localFileAccessWarning: String? = nil
    @State private var dropTargeted: Bool = false

    // Remote Pane state
    @State private var remoteDir: String = "DESKTOP"
    @State private var remoteInput: String = "DESKTOP"
    @State private var remoteEntries: [RemoteDirEntry] = []
    @State private var remoteLoading: Bool = false
    @State private var remoteReady = false
    @State private var remoteRequestId = UUID()
    @State private var transferAuthGeneration = UUID()
    @State private var remoteError: String? = nil
    @State private var remotePermissionBanner: String? = nil
    @State private var mkdirOpen: Bool = false
    @State private var mkdirName: String = ""
    @State private var mkdirBusy: Bool = false
    @State private var confirmDeleteName: String? = nil

    // Transfer Activity Log
    @State private var transfers: [MacTransferRecord] = []
    @State private var busyTransferKey: String? = nil
    private struct TransferContext {
        let targetId: String
        let hubWs: String
        let forceRelay: Bool
        let remotePath: String
        let localPath: String
        let direction: String
        let name: String
        let recordId: String
        let authGeneration: UUID
        let toolsReceipt: ToolRequestReceipt
        let deviceLabel: String
        let directory: String
        let mobile: Bool
        let remaining: [URL]
        func matches(_ progress: FileTransferProgress) -> Bool {
            remotePath == progress.remotePath && localPath == progress.localPath && direction == progress.direction
        }
    }
    @State private var activeTransferContext: TransferContext?
    @State private var pausedTransferContext: TransferContext?

    /// Full main-console initializer
    init(
        bridge: QlinkBridge,
        account: MacAccountStore,
        hostManager: MacHostManager? = nil,
        palette: QPalette,
        initialDeviceId: String? = nil,
        isCompactDrawer: Bool = false
    ) {
        self.bridge = bridge
        self._telemetryStore = ObservedObject(wrappedValue: bridge.telemetryStore)
        self._viewToolsReceipt = State(initialValue: bridge.captureToolsRequestReceipt())
        self.account = account
        self.hostManager = hostManager
        self.palette = palette
        self.hubWsUrlOverride = nil
        self.initialDeviceId = initialDeviceId ?? ""
        self.forceRelayOverride = nil
        self.isCompactDrawer = isCompactDrawer
    }

    /// Backwards-compatible initializer for `MacRemoteWindowView` drawer
    init(
        bridge: QlinkBridge,
        hubWsUrl: String,
        targetDeviceId: String,
        forceRelay: Bool = false
    ) {
        self.bridge = bridge
        self._telemetryStore = ObservedObject(wrappedValue: bridge.telemetryStore)
        self._viewToolsReceipt = State(initialValue: bridge.captureToolsRequestReceipt())
        self.account = nil
        self.hostManager = nil
        self.palette = QPalette(isDark: false)
        self.hubWsUrlOverride = hubWsUrl
        self.initialDeviceId = targetDeviceId
        self.forceRelayOverride = forceRelay
        self.isCompactDrawer = true
    }

    private var effectiveHubHttp: String {
        if let account { return account.hubHttp }
        if let hubWsUrlOverride { return HubAccountClient.normalizeHttp(hubWsUrlOverride) }
        return HubAccountClient.defaultHubHttp
    }

    private var effectiveHubWs: String {
        hubWsUrlOverride ?? HubAccountClient.httpToWs(effectiveHubHttp)
    }

    private var effectiveForceRelay: Bool {
        if let ov = forceRelayOverride { return ov }
        guard let account else { return false }
        return account.allowPureRelayFromHub && account.forcePureRelay
    }

    private var remoteCandidates: [AccountDevice] {
        guard let account else { return [] }
        return account.devices.filter { $0.device_id != bridge.localDeviceId }
    }

    private var activeDevice: AccountDevice? {
        let requested = selectedDeviceId.isEmpty ? initialDeviceId : selectedDeviceId
        if !requested.isEmpty {
            return remoteCandidates.first(where: { $0.device_id == requested })
        }
        return remoteCandidates.first(where: { $0.online }) ?? remoteCandidates.first
    }

    private var effectiveTargetId: String {
        if !selectedDeviceId.isEmpty { return selectedDeviceId }
        if !initialDeviceId.isEmpty { return initialDeviceId }
        return activeDevice?.device_id ?? ""
    }

    private var activeIsMobile: Bool {
        if let dev = activeDevice {
            return qIsMobileOs(dev.os_name)
        }
        return false
    }

    private var activeDeviceLabel: String {
        activeDevice?.displayLabel ?? (effectiveTargetId.isEmpty ? "远端设备" : effectiveTargetId)
    }

    private var isTargetOnline: Bool {
        if let dev = activeDevice { return dev.online }
        return account == nil && !effectiveTargetId.isEmpty
    }

    var body: some View {
        VStack(spacing: 0) {
            if !isCompactDrawer {
                topHeaderAndPills
                    .padding(.bottom, 10)
            }

            if isCompactDrawer {
                compactRemoteOnlyView
            } else {
                dualPaneWorkspace
            }

            if !transfers.isEmpty || (bridge.isToolsRequestCurrent(viewToolsReceipt) && telemetryStore.activeFileTransfer != nil) {
                transferActivityBar
                    .padding(.top, 10)
            }
        }
        .onDrop(of: [.fileURL], isTargeted: $dropTargeted) { providers in
            handleDropProviders(providers)
        }
        .onAppear {
            if selectedDeviceId.isEmpty {
                selectedDeviceId = initialDeviceId.isEmpty ? (activeDevice?.device_id ?? "") : initialDeviceId
            }
            if localDir.isEmpty {
                let startDir = account?.defaultDownloadDir ?? localPathFor(.downloadsDirectory)
                loadLocalDir(startDir)
            }
            if !effectiveTargetId.isEmpty && isTargetOnline && !remoteReady {
                let startRemote = activeIsMobile ? "" : "DESKTOP"
                loadRemoteDir(startRemote)
            }
        }
        .onChange(of: remoteCandidates.map(\.device_id)) { _ in
            if selectedDeviceId.isEmpty, let best = activeDevice {
                selectDevice(best.device_id)
            }
        }
        .onChange(of: initialDeviceId) { nextId in
            if !nextId.isEmpty && nextId != selectedDeviceId {
                selectDevice(nextId)
            }
        }
        .onChange(of: isTargetOnline) { online in
            if online && remoteLoading { return }
            remoteRequestId = UUID()
            remoteReady = false
            remoteLoading = false
            remoteEntries = []
            remotePermissionBanner = nil
            if online {
                loadRemoteDir(remoteDir)
            }
        }
        .onChange(of: effectiveHubWs) { _ in
            transferAuthGeneration = UUID()
            if let paused = pausedTransferContext {
                updateRecord(id: paused.recordId, status: "error", detail: "连接服务已变更，请重新发起传输")
                pausedTransferContext = nil
            }
            if isTargetOnline { loadRemoteDir(remoteDir) }
        }
        .onChange(of: effectiveForceRelay) { _ in
            if isTargetOnline { loadRemoteDir(remoteDir) }
        }
        .onChange(of: account?.token) { _ in
            transferAuthGeneration = UUID()
            if let paused = pausedTransferContext {
                updateRecord(id: paused.recordId, status: "error", detail: "账号已变更，请重新发起传输")
                pausedTransferContext = nil
                account?.showToast("账号已变更，已取消续传；原文件保留")
            }
            if isTargetOnline { loadRemoteDir(remoteDir) }
        }
        .onDisappear {
            remoteRequestId = UUID()
            remoteReady = false
        }
    }

    // MARK: - Top Header & Target Device Capsule Switcher

    private var topHeaderAndPills: some View {
        VStack(spacing: 10) {
            HStack(spacing: 10) {
                HStack(spacing: 10) {
                    Text("文件传输")
                        .font(.system(size: 22, weight: .bold))
                        .foregroundStyle(palette.textPrimary)
                    if let dev = activeDevice {
                        QStatusBadge(state: dev.online ? .online : .offline, palette: palette)
                    }
                }
                Spacer()

                if !localSelectedNames.isEmpty {
                    Button {
                        uploadSelectedLocalFiles()
                    } label: {
                        Label("上传已选 (\(localSelectedNames.count))", systemImage: "arrow.up.circle.fill")
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    .disabled(!isTargetOnline || busyTransferKey != nil)
                }

                Button {
                    let target = localDir.isEmpty ? (account?.defaultDownloadDir ?? NSHomeDirectory()) : localDir
                    NSWorkspace.shared.open(URL(fileURLWithPath: target))
                } label: {
                    Label("打开本地目录", systemImage: "folder")
                }
                .buttonStyle(.bordered)
                .controlSize(.small)

                Button {
                    pickFilesAndUpload()
                } label: {
                    Label("选择文件上传", systemImage: "arrow.up.doc")
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
                .disabled(effectiveTargetId.isEmpty || !isTargetOnline || busyTransferKey != nil)
            }

            // Target device capsule bar + drop zone hint
            HStack(spacing: 10) {
                Text("目标设备")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(palette.textSecondary)
                    .fixedSize()

                if remoteCandidates.isEmpty {
                    HStack(spacing: 8) {
                        Text(account?.isLoadingDevices == true ? "正在加载设备列表..." : "暂无其他可传输设备")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textTertiary)
                        if let account, !account.isLoadingDevices {
                            Button("刷新") {
                                Task { await account.refreshDevices(silent: false, retryCount: 2) }
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.mini)
                        }
                    }
                    Spacer(minLength: 8)
                } else {
                    MacHorizontalDragWheelScrollView {
                        HStack(spacing: 7) {
                            ForEach(remoteCandidates) { d in
                                let isSelected = (d.device_id == effectiveTargetId)
                                let dMobile = qIsMobileOs(d.os_name)
                                Button {
                                    selectDevice(d.device_id)
                                } label: {
                                    HStack(spacing: 6) {
                                        QOsTileIcon(osName: d.os_name, online: d.online, size: 18)
                                        Text(d.displayLabel)
                                            .font(.system(size: 12.5, weight: isSelected ? .semibold : .medium))
                                            .foregroundStyle(isSelected ? palette.accent : palette.textPrimary)
                                            .lineLimit(1)
                                        Text(dMobile ? "手机" : "电脑")
                                            .font(.system(size: 10.5, weight: .medium))
                                            .foregroundStyle(palette.textSecondary)
                                            .padding(.horizontal, 5)
                                            .padding(.vertical, 1)
                                            .background(palette.bgSubtle, in: Capsule())
                                        Circle()
                                            .fill(d.online ? palette.green : Color.gray.opacity(0.45))
                                            .frame(width: 6, height: 6)
                                    }
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 5.5)
                                    .background(
                                        isSelected ? palette.bgActive : palette.bgSubtle,
                                        in: Capsule()
                                    )
                                    .overlay(
                                        Capsule().strokeBorder(isSelected ? palette.accent.opacity(0.45) : palette.borderHairline, lineWidth: 1)
                                    )
                                }
                                .buttonStyle(.plain)
                            }
                        }
                        .padding(.vertical, 2)
                    }
                    .frame(maxWidth: .infinity)
                    .frame(height: 34)
                }

                HStack(spacing: 5) {
                    Image(systemName: "tray.and.arrow.down")
                        .font(.system(size: 12))
                        .foregroundStyle(dropTargeted ? palette.accent : palette.textTertiary)
                    Text(dropTargeted ? "松手上传至「\(activeDeviceLabel)」" : "拖拽文件到此即可上传")
                        .font(.system(size: 11.5))
                        .foregroundStyle(dropTargeted ? palette.accent : palette.textTertiary)
                }
                .fixedSize()
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .background(dropTargeted ? palette.accentSoft : palette.bgCard, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .strokeBorder(dropTargeted ? palette.accent : palette.borderCard, style: dropTargeted ? StrokeStyle(lineWidth: 1.5, dash: [5, 3]) : StrokeStyle(lineWidth: 1))
            )
        }
    }

    // MARK: - Dual-Pane Finder Split Workspace

    private var dualPaneWorkspace: some View {
        HStack(spacing: 12) {
            localPane
            remotePane
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    // MARK: Left Pane — Local Files

    private var localPane: some View {
        VStack(spacing: 0) {
            // Pane Header & Quick Paths (strict single-line layout matching Windows FileTransferView)
            HStack(spacing: 5) {
                HStack(spacing: 6) {
                    Image(systemName: "internaldrive.fill")
                        .font(.system(size: 12))
                        .foregroundStyle(palette.accent)
                        .frame(width: 22, height: 22)
                        .background(palette.accentSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    Text("本机文件")
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(palette.textPrimary)
                        .lineLimit(1)
                        .fixedSize(horizontal: true, vertical: false)
                }

                Spacer(minLength: 4)

                HStack(spacing: 4) {
                    pillBtn(icon: "arrow.up", help: "上一级") { navigateLocalUp() }
                    pillBtn(title: "桌面") { loadLocalDir(localPathFor(.desktopDirectory)) }
                    pillBtn(title: "下载") { loadLocalDir(localPathFor(.downloadsDirectory)) }
                    pillBtn(title: "主目录") { loadLocalDir(NSHomeDirectory()) }
                    pillBtn(icon: "arrow.clockwise", help: "刷新") { loadLocalDir(localDir) }
                }
                .fixedSize(horizontal: true, vertical: false)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 9)

            // Breadcrumb / Path input
            HStack(spacing: 6) {
                TextField("本地目录路径", text: $localInput)
                    .textFieldStyle(.roundedBorder)
                    .font(.system(size: 11.5, design: .monospaced))
                    .onSubmit { loadLocalDir(localInput) }
            }
            .padding(.horizontal, 12)
            .padding(.bottom, 8)

            localBreadcrumbBar

            if let warn = localFileAccessWarning ?? hostManager?.fileAccessWarning, !warn.isEmpty {
                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 12))
                        .foregroundStyle(palette.orange)
                        .padding(.top, 1)
                    Text(warn)
                        .font(.system(size: 11.5))
                        .foregroundStyle(palette.textSecondary)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 4)
                    Button("前往授权") {
                        MacSystemServices.shared.openSystemPrivacyPane(.filesAndFolders)
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.mini)
                    Button {
                        localFileAccessWarning = nil
                        hostManager?.clearFileAccessWarning()
                    } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 10.5, weight: .semibold))
                            .foregroundStyle(palette.textTertiary)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .background(palette.orangeSoft.opacity(0.65))
            }

            Divider().overlay(palette.borderHairline)

            if localLoading {
                ProgressView("正在读取本机目录...")
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if localEntries.isEmpty {
                VStack(spacing: 6) {
                    Image(systemName: "folder")
                        .font(.system(size: 24))
                        .foregroundStyle(palette.textTertiary)
                    Text("当前目录为空")
                        .font(.system(size: 12.5))
                        .foregroundStyle(palette.textTertiary)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(localEntries) { entry in
                            let fullPath = (localDir as NSString).appendingPathComponent(entry.name)
                            let checked = localSelectedNames.contains(entry.name)
                            let isUploading = busyTransferKey == "up:\(fullPath)"

                            HStack(spacing: 8) {
                                if !entry.is_dir {
                                    Button {
                                        if checked { localSelectedNames.remove(entry.name) }
                                        else { localSelectedNames.insert(entry.name) }
                                    } label: {
                                        Image(systemName: checked ? "checkmark.square.fill" : "square")
                                            .font(.system(size: 13))
                                            .foregroundStyle(checked ? palette.accent : palette.textTertiary)
                                    }
                                    .buttonStyle(.plain)
                                }

                                Image(systemName: entry.is_dir ? "folder.fill" : "doc.fill")
                                    .font(.system(size: 13))
                                    .foregroundStyle(entry.is_dir ? palette.accent : palette.textSecondary)
                                    .frame(width: 18)

                                VStack(alignment: .leading, spacing: 1) {
                                    Text(entry.name)
                                        .font(.system(size: 12.5, weight: .medium))
                                        .foregroundStyle(palette.textPrimary)
                                        .lineLimit(1)
                                    Text(entry.is_dir ? "文件夹" : qFormatBytes(entry.size))
                                        .font(.system(size: 10.5))
                                        .foregroundStyle(palette.textTertiary)
                                }

                                Spacer()

                                if !entry.is_dir {
                                    Button {
                                        uploadLocalFiles([URL(fileURLWithPath: fullPath)])
                                    } label: {
                                        HStack(spacing: 3) {
                                            Image(systemName: "arrow.up")
                                                .font(.system(size: 10.5))
                                            Text(isUploading ? "发送中" : "上传")
                                                .font(.system(size: 11, weight: .medium))
                                        }
                                    }
                                    .buttonStyle(.bordered)
                                    .controlSize(.mini)
                                    .disabled(!isTargetOnline || busyTransferKey != nil)
                                }
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 7)
                            .contentShape(Rectangle())
                            .onTapGesture(count: 2) {
                                if entry.is_dir {
                                    loadLocalDir(fullPath)
                                } else if isTargetOnline && busyTransferKey == nil {
                                    uploadLocalFiles([URL(fileURLWithPath: fullPath)])
                                }
                            }
                            .onTapGesture {
                                if entry.is_dir {
                                    loadLocalDir(fullPath)
                                }
                            }

                            Divider().overlay(palette.borderHairline)
                        }
                    }
                }
            }
        }
        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
    }

    private var localBreadcrumbBar: some View {
        let parts = localDir.split(separator: "/", omittingEmptySubsequences: true).map(String.init)
        return ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 3) {
                Button("/") { loadLocalDir("/") }
                    .buttonStyle(.plain)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(palette.accent)
                ForEach(Array(parts.enumerated()), id: \.offset) { idx, part in
                    Text("›")
                        .font(.system(size: 11))
                        .foregroundStyle(palette.textTertiary)
                    Button(part) {
                        let target = "/" + parts.prefix(idx + 1).joined(separator: "/")
                        loadLocalDir(target)
                    }
                    .buttonStyle(.plain)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(idx == parts.count - 1 ? palette.textPrimary : palette.accent)
                }
            }
            .padding(.horizontal, 12)
            .padding(.bottom, 6)
        }
    }

    // MARK: Right Pane — Remote Device Files

    private var remotePane: some View {
        VStack(spacing: 0) {
            HStack(spacing: 5) {
                HStack(spacing: 6) {
                    Image(systemName: activeIsMobile ? "iphone" : "desktopcomputer")
                        .font(.system(size: 12))
                        .foregroundStyle(palette.indigo)
                        .frame(width: 22, height: 22)
                        .background(palette.indigoSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    Text(activeDeviceLabel)
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(palette.textPrimary)
                        .lineLimit(1)
                        .truncationMode(.tail)
                }
                .layoutPriority(0)

                Spacer(minLength: 4)

                HStack(spacing: 4) {
                    pillBtn(icon: "arrow.up", help: "上一级", disabled: !isTargetOnline || remoteLoading) {
                        navigateRemoteUp()
                    }
                    if activeIsMobile {
                        pillBtn(title: "根目录", disabled: !isTargetOnline || remoteLoading) {
                            loadRemoteDir("")
                        }
                        pillBtn(icon: "folder.badge.plus", help: "在手机目录新建文件夹", disabled: !isTargetOnline || remoteLoading) {
                            mkdirOpen.toggle()
                        }
                    } else {
                        pillBtn(title: "桌面", disabled: !isTargetOnline || remoteLoading) {
                            loadRemoteDir("DESKTOP")
                        }
                        pillBtn(title: "下载", disabled: !isTargetOnline || remoteLoading) {
                            loadRemoteDir("DOWNLOADS")
                        }
                        pillBtn(title: "盘符", disabled: !isTargetOnline || remoteLoading) {
                            loadRemoteDir("DRIVES")
                        }
                    }
                    pillBtn(icon: "arrow.clockwise", help: "刷新远端目录", disabled: !isTargetOnline || remoteLoading) {
                        loadRemoteDir(remoteDir)
                    }
                }
                .fixedSize(horizontal: true, vertical: false)
                .layoutPriority(1)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 9)

            HStack(spacing: 6) {
                TextField(
                    activeIsMobile ? "输入手机目录路径（留空为根目录）" : "输入远端路径（如 DESKTOP 或 C:\\Users）",
                    text: $remoteInput
                )
                .textFieldStyle(.roundedBorder)
                .font(.system(size: 11.5, design: .monospaced))
                .disabled(!isTargetOnline)
                .onSubmit { loadRemoteDir(remoteInput) }
            }
            .padding(.horizontal, 12)
            .padding(.bottom, 8)

            if let perm = remotePermissionBanner {
                HStack(spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(palette.orange)
                    Text(perm)
                        .font(.system(size: 11.5))
                        .foregroundStyle(palette.textPrimary)
                    Spacer()
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 7)
                .background(palette.orangeSoft)
            }

            if activeIsMobile && mkdirOpen && isTargetOnline {
                HStack(spacing: 6) {
                    TextField("输入新建文件夹名称", text: $mkdirName)
                        .textFieldStyle(.roundedBorder)
                        .disabled(mkdirBusy)
                        .onSubmit { createMobileMkdir() }
                    Button(mkdirBusy ? "创建中..." : "创建") {
                        createMobileMkdir()
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    .disabled(mkdirBusy || mkdirName.trimmingCharacters(in: .whitespaces).isEmpty)
                    Button("取消") {
                        mkdirOpen = false
                        mkdirName = ""
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 7)
                .background(palette.bgSubtle)
            }

            Divider().overlay(palette.borderHairline)

            if effectiveTargetId.isEmpty {
                VStack(spacing: 8) {
                    Image(systemName: "desktopcomputer")
                        .font(.system(size: 26))
                        .foregroundStyle(palette.textTertiary)
                    Text("请选择一台在线远端设备")
                        .font(.system(size: 12.5))
                        .foregroundStyle(palette.textTertiary)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if !isTargetOnline {
                VStack(spacing: 8) {
                    Image(systemName: activeIsMobile ? "iphone.slash" : "wifi.slash")
                        .font(.system(size: 26))
                        .foregroundStyle(palette.textTertiary)
                    Text("「\(activeDeviceLabel)」当前离线")
                        .font(.system(size: 12.5))
                        .foregroundStyle(palette.textTertiary)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if remoteLoading || (!remoteReady && remoteError == nil) {
                ProgressView("正在读取远端目录...")
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if let err = remoteError {
                VStack(spacing: 10) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 24))
                        .foregroundStyle(palette.orange)
                    Text(err)
                        .font(.system(size: 12.5))
                        .foregroundStyle(palette.red)
                        .multilineTextAlignment(.center)
                        .padding(.horizontal, 16)
                    Button("重试") { loadRemoteDir(remoteDir) }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if remoteEntries.isEmpty {
                VStack(spacing: 6) {
                    Image(systemName: "folder")
                        .font(.system(size: 24))
                        .foregroundStyle(palette.textTertiary)
                    Text(remotePermissionBanner == nil ? "远端当前目录为空" : "Qlink 接收目录为空")
                        .font(.system(size: 12.5))
                        .foregroundStyle(palette.textTertiary)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(remoteEntries) { entry in
                            let isDownloading = busyTransferKey == "dl:\(entry.name)"
                            let isDeleting = busyTransferKey == "del:\(entry.name)"
                            let confirmingDel = confirmDeleteName == entry.name

                            HStack(spacing: 8) {
                                Image(systemName: entry.is_dir ? "folder.fill" : "doc.fill")
                                    .font(.system(size: 13))
                                    .foregroundStyle(entry.is_dir ? palette.accent : palette.textSecondary)
                                    .frame(width: 18)

                                VStack(alignment: .leading, spacing: 1) {
                                    Text(entry.name)
                                        .font(.system(size: 12.5, weight: .medium))
                                        .foregroundStyle(palette.textPrimary)
                                        .lineLimit(1)
                                    Text(entry.is_dir ? "文件夹" : qFormatBytes(entry.size))
                                        .font(.system(size: 10.5))
                                        .foregroundStyle(palette.textTertiary)
                                }

                                Spacer()

                                if !entry.is_dir && !confirmingDel {
                                    Button {
                                        downloadRemoteEntry(entry, saveToCurrentLocalDir: !isCompactDrawer)
                                    } label: {
                                        HStack(spacing: 3) {
                                            Image(systemName: "arrow.down")
                                                .font(.system(size: 10.5))
                                            Text(isDownloading ? "下载中" : "下载")
                                                .font(.system(size: 11, weight: .medium))
                                        }
                                    }
                                    .buttonStyle(.bordered)
                                    .controlSize(.mini)
                                    .disabled(busyTransferKey != nil)
                                }

                                if activeIsMobile {
                                    if confirmingDel {
                                        Button(isDeleting ? "删除中" : "确认删", role: .destructive) {
                                            deleteMobileEntry(entry)
                                        }
                                        .buttonStyle(.borderedProminent)
                                        .tint(palette.red)
                                        .controlSize(.mini)
                                        .disabled(busyTransferKey != nil)

                                        Button("取消") { confirmDeleteName = nil }
                                            .buttonStyle(.bordered)
                                            .controlSize(.mini)
                                    } else {
                                        Button {
                                            confirmDeleteName = entry.name
                                        } label: {
                                            Image(systemName: "trash")
                                                .font(.system(size: 11))
                                                .foregroundStyle(palette.textTertiary)
                                        }
                                        .buttonStyle(.plain)
                                        .disabled(busyTransferKey != nil)
                                    }
                                }
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 7)
                            .contentShape(Rectangle())
                            .onTapGesture {
                                if entry.is_dir {
                                    openRemoteDirectory(entry)
                                }
                            }

                            Divider().overlay(palette.borderHairline)
                        }
                    }
                }
            }
        }
        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
    }

    // MARK: - Compact Drawer Fallback (for MacRemoteWindowView)

    private var compactRemoteOnlyView: some View {
        VStack(spacing: 0) {
            HStack(spacing: 6) {
                Button { navigateRemoteUp() } label: {
                    Image(systemName: "chevron.left")
                }
                .disabled(remoteDir.isEmpty || remoteLoading)
                TextField("远程路径", text: $remoteInput)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit { loadRemoteDir(remoteInput) }
                Button { loadRemoteDir(remoteInput) } label: {
                    Image(systemName: "arrow.clockwise")
                }
                .disabled(remoteLoading || effectiveTargetId.isEmpty)
                Button { pickFilesAndUpload() } label: {
                    Label("上传", systemImage: "arrow.up.doc")
                }
                .disabled(effectiveTargetId.isEmpty)
            }
            .padding(10)

            Divider()

            remotePane
        }
    }

    // MARK: - Bottom Transfer Activity Log Strip

    private var transferActivityBar: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("最近传输记录 (\(transfers.count))")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(palette.textSecondary)
                Spacer()
                if !transfers.isEmpty {
                    Button("清空") { transfers.removeAll() }
                        .buttonStyle(.plain)
                        .font(.system(size: 11.5))
                        .foregroundStyle(palette.textTertiary)
                }
            }

            if bridge.isToolsRequestCurrent(viewToolsReceipt), let prog = telemetryStore.activeFileTransfer {
                HStack(spacing: 10) {
                    Image(systemName: prog.direction == "upload" ? "arrow.up.circle.fill" : "arrow.down.circle.fill")
                        .foregroundStyle(palette.accent)
                    VStack(alignment: .leading, spacing: 3) {
                        HStack {
                            Text(prog.name)
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(palette.textPrimary)
                                .lineLimit(1)
                            Spacer()
                            Text("\(qFormatBytes(prog.doneBytes)) / \(qFormatBytes(prog.totalBytes)) · \(qFormatBytes(prog.speedBps))/s")
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(palette.textSecondary)
                        }
                        ProgressView(value: prog.fraction)
                    }
                    if prog.state == "running" {
                        if let ctx = activeTransferContext, ctx.matches(prog) {
                            Button("暂停") {
                                bridge.pauseFileTransfer(prog)
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.mini)
                            .disabled(prog.toolsGeneration == nil || !bridge.isToolsRequestCurrent(ctx.toolsReceipt))
                        }
                    } else if (prog.state == "paused" || prog.state == "error"),
                              let ctx = pausedTransferContext, ctx.matches(prog) {
                        Button("恢复") {
                            resumePausedTransfer(ctx)
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.mini)
                        .disabled(!canResume(ctx) || busyTransferKey != nil)
                        .help(canResume(ctx) ? "恢复传输" : "切回原设备后恢复")
                        Button("取消") {
                            if !ctx.remaining.isEmpty { account?.showToast("已取消，剩余文件未发送") }
                            pausedTransferContext = nil
                            activeTransferContext = nil
                            bridge.activeFileTransfer = nil
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.mini)
                    } else {
                        Button("关闭") {
                            bridge.activeFileTransfer = nil
                        }
                        .buttonStyle(.plain)
                        .font(.system(size: 11.5))
                    }
                }
                .padding(8)
                .background(palette.accentSoft.opacity(0.6), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            }

            ForEach(transfers.prefix(3)) { rec in
                HStack(spacing: 8) {
                    Image(systemName: rec.direction == "upload" ? "arrow.up.circle" : "arrow.down.circle")
                        .font(.system(size: 12.5))
                        .foregroundStyle(rec.direction == "upload" ? palette.accent : palette.indigo)
                    Text(rec.fileName)
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(palette.textPrimary)
                        .lineLimit(1)
                    Text(rec.detail)
                        .font(.system(size: 11.5))
                        .foregroundStyle(palette.textSecondary)
                        .lineLimit(1)
                    Spacer()
                    Text(rec.time)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(palette.textTertiary)
                    Text(rec.status == "done" ? "✓" : (rec.status == "running" ? "传输中" : "失败"))
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(rec.status == "done" ? palette.greenText : (rec.status == "running" ? palette.accent : palette.red))
                }
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
    }

    // MARK: - Helpers

    private func pillBtn(title: String? = nil, icon: String? = nil, help: String? = nil, disabled: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Group {
                if let icon, let title {
                    Label(title, systemImage: icon)
                } else if let icon {
                    Image(systemName: icon)
                } else if let title {
                    Text(title)
                }
            }
            .lineLimit(1)
            .fixedSize(horizontal: true, vertical: false)
            .font(.system(size: 11, weight: .medium))
            .foregroundStyle(disabled ? palette.textTertiary : palette.textPrimary)
            .padding(.horizontal, icon != nil && title == nil ? 7 : 8)
            .padding(.vertical, 4)
            .background(palette.bgSubtle, in: Capsule())
        }
        .buttonStyle(.plain)
        .fixedSize(horizontal: true, vertical: false)
        .disabled(disabled)
        .help(help ?? title ?? "")
    }

    private func selectDevice(_ id: String) {
        remoteRequestId = UUID()
        remoteReady = false
        remoteLoading = false
        remoteEntries = []
        selectedDeviceId = id
        mkdirOpen = false
        mkdirName = ""
        confirmDeleteName = nil
        remoteError = nil
        remotePermissionBanner = nil
        let isMob = account?.devices.first(where: { $0.device_id == id }).map { qIsMobileOs($0.os_name) } ?? false
        let startDir = isMob ? "" : "DESKTOP"
        remoteDir = startDir
        remoteInput = startDir
        if isTargetOnline {
            loadRemoteDir(startDir)
        } else {
            remoteEntries = []
        }
    }

    private func localPathFor(_ dir: FileManager.SearchPathDirectory) -> String {
        FileManager.default.urls(for: dir, in: .userDomainMask).first?.path ?? NSHomeDirectory()
    }

    private func loadLocalDir(_ path: String) {
        let resolved = path.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? NSHomeDirectory() : path
        localLoading = true
        localSelectedNames.removeAll()
        let fm = FileManager.default
        if !fm.fileExists(atPath: resolved) {
            do {
                try fm.createDirectory(atPath: resolved, withIntermediateDirectories: true)
            } catch {
                recordLocalFilePermissionWarningIfNeeded(error, path: resolved)
            }
        }
        let urls: [URL]
        do {
            urls = try fm.contentsOfDirectory(
                at: URL(fileURLWithPath: resolved),
                includingPropertiesForKeys: [.isDirectoryKey, .fileSizeKey, .contentModificationDateKey],
                options: [.skipsHiddenFiles]
            )
            localFileAccessWarning = nil
            hostManager?.clearFileAccessWarning()
        } catch {
            urls = []
            recordLocalFilePermissionWarningIfNeeded(error, path: resolved)
        }
        let parsed: [RemoteDirEntry] = urls.compactMap { u in
            let vals = try? u.resourceValues(forKeys: [.isDirectoryKey, .fileSizeKey, .contentModificationDateKey])
            let isDir = vals?.isDirectory ?? false
            let size = isDir ? 0 : UInt64(max(0, vals?.fileSize ?? 0))
            let mod = UInt64(max(0, Int64(vals?.contentModificationDate?.timeIntervalSince1970 ?? 0)))
            return RemoteDirEntry(name: u.lastPathComponent, is_dir: isDir, size: size, modified_unix_s: mod)
        }.sorted { a, b in
            if a.is_dir != b.is_dir { return a.is_dir && !b.is_dir }
            return a.name.localizedStandardCompare(b.name) == .orderedAscending
        }
        localDir = resolved
        localInput = resolved
        localEntries = parsed
        localLoading = false
    }

    private func recordLocalFilePermissionWarningIfNeeded(_ error: Error, path: String) {
        if let warn = MacSystemServices.filePermissionWarning(for: error, path: path) {
            localFileAccessWarning = warn
            hostManager?.reportFileAccessError(error, path: path)
        }
    }

    private func navigateLocalUp() {
        let parent = (localDir as NSString).deletingLastPathComponent
        loadLocalDir(parent.isEmpty ? "/" : parent)
    }

    private func loadRemoteDir(_ path: String) {
        let tid = effectiveTargetId
        guard !tid.isEmpty, isTargetOnline else { return }
        let request = UUID()
        remoteRequestId = request
        remoteReady = false
        remoteEntries = []
        remoteLoading = true
        remoteError = nil
        remotePermissionBanner = nil
        confirmDeleteName = nil
        remoteDir = path
        remoteInput = path
        let isMob = activeIsMobile
        let hubWs = effectiveHubWs
        let hubHttp = effectiveHubHttp
        let relay = effectiveForceRelay
        let token = account?.token
        let toolsReceipt = bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
        let reqPath = isMob ? ((path.isEmpty || path == "DESKTOP" || path == "DRIVES") ? "/" : path) : path

        Task {
            do {
                let listing = try await bridge.listRemoteDir(
                    hubUrl: hubWs,
                    targetId: tid,
                    remotePath: reqPath,
                    forceRelay: relay,
                    receipt: toolsReceipt
                )
                await MainActor.run {
                    guard request == remoteRequestId, effectiveTargetId == tid,
                          effectiveHubWs == hubWs, effectiveForceRelay == relay,
                          account?.token == token, isTargetOnline, bridge.isToolsRequestCurrent(toolsReceipt) else { return }
                    let resolved = listing.path.isEmpty ? reqPath : listing.path
                    self.remoteDir = resolved
                    self.remoteInput = resolved
                    self.remoteEntries = listing.entries.sorted { a, b in
                        if a.is_dir != b.is_dir { return a.is_dir && !b.is_dir }
                        return a.name.localizedStandardCompare(b.name) == .orderedAscending
                    }
                    self.remoteReady = true
                    self.remoteLoading = false
                }
            } catch let p2pError {
                // For legacy mobile peers without native P2P file_host, fall back to lightweight
                // metadata-only directory listing (file download/upload always stays pure P2P QUIC).
                let message = p2pError.localizedDescription
                let denied = message.contains("权限") || message.contains("允许")
                    || message.lowercased().contains("permission") || message.lowercased().contains("disabled")
                let stillCurrent = await MainActor.run {
                    request == remoteRequestId && effectiveTargetId == tid && isTargetOnline
                        && effectiveHubWs == hubWs && effectiveForceRelay == relay && account?.token == token
                        && bridge.isToolsRequestCurrent(toolsReceipt)
                }
                guard stillCurrent, !(p2pError is CancellationError) else { return }
                if !denied, isMob, let tok = token, !tok.isEmpty {
                    do {
                        let res = try await MobileFileAgent.listRemoteMobileDir(
                            hubHttp: hubHttp,
                            token: tok,
                            targetDeviceId: tid,
                            path: reqPath
                        )
                        await MainActor.run {
                            guard request == remoteRequestId, effectiveTargetId == tid,
                                  effectiveHubWs == hubWs, effectiveForceRelay == relay,
                                  account?.token == token, isTargetOnline, bridge.isToolsRequestCurrent(toolsReceipt) else { return }
                            self.remoteDir = res.path
                            self.remoteInput = res.path
                            self.remotePermissionBanner = res.permissionNeeded
                                ? "对方手机未授予全部文件访问权限，当前仅显示 Qlink 接收目录"
                                : nil
                            self.remoteEntries = res.entries.sorted { a, b in
                                if a.is_dir != b.is_dir { return a.is_dir && !b.is_dir }
                                return a.name.localizedStandardCompare(b.name) == .orderedAscending
                            }
                            self.remoteReady = true
                            self.remoteLoading = false
                        }
                        return
                    } catch {}
                }
                await MainActor.run {
                    guard request == remoteRequestId, effectiveTargetId == tid,
                          effectiveHubWs == hubWs, effectiveForceRelay == relay,
                          account?.token == token, isTargetOnline, bridge.isToolsRequestCurrent(toolsReceipt) else { return }
                    let msg = message
                    if denied {
                        self.remotePermissionBanner = "远端设备文件访问受限或已关闭协同文件传输：\(msg)"
                    }
                    self.remoteError = msg
                    self.remoteEntries = []
                    self.remoteLoading = false
                }
            }
        }
    }

    private func openRemoteDirectory(_ entry: RemoteDirEntry) {
        guard remoteReady, !remoteLoading else { return }
        if activeIsMobile {
            let next = joinMobilePath(base: remoteDir, child: entry.name)
            loadRemoteDir(next)
            return
        }
        let trimmedDir = remoteDir.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        if trimmedDir == "DRIVES" && (entry.name.hasSuffix("\\") || entry.name.hasSuffix(":")) {
            let drive = entry.name.hasSuffix("\\") ? entry.name : "\(entry.name)\\"
            loadRemoteDir(drive)
            return
        }
        let next = joinDesktopPath(base: remoteDir, child: entry.name)
        loadRemoteDir(next)
    }

    private func navigateRemoteUp() {
        if activeIsMobile {
            let trimmed = remoteDir.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            if trimmed.isEmpty {
                loadRemoteDir("")
                return
            }
            var parts = trimmed.split(separator: "/").map(String.init)
            if parts.count <= 1 {
                loadRemoteDir("")
                return
            }
            parts.removeLast()
            loadRemoteDir("/" + parts.joined(separator: "/"))
        } else {
            let trimmed = remoteDir.trimmingCharacters(in: CharacterSet(charactersIn: "/\\"))
            let upper = trimmed.uppercased()
            if trimmed.isEmpty || upper == "DRIVES" || upper == "DESKTOP" || upper == "DOWNLOADS" {
                loadRemoteDir("DRIVES")
                return
            }
            let sep: Character = remoteDir.contains("\\") ? "\\" : "/"
            var parts = trimmed.split(separator: sep).map(String.init)
            if parts.count <= 1 {
                loadRemoteDir("DRIVES")
                return
            }
            parts.removeLast()
            let prefix = remoteDir.hasPrefix("/") ? "/" : ""
            let next = prefix + parts.joined(separator: String(sep))
            loadRemoteDir(next.hasSuffix(":") ? "\(next)\\" : next)
        }
    }

    private func joinDesktopPath(base: String, child: String) -> String {
        if base.isEmpty || base.uppercased() == "DRIVES" { return child }
        let sep = base.contains("\\") ? "\\" : "/"
        if base.hasSuffix("/") || base.hasSuffix("\\") {
            return base + child
        }
        return base + sep + child
    }

    private func joinMobilePath(base: String, child: String) -> String {
        let cleanChild = child.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        let cleanBase = base.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        if cleanBase.isEmpty { return "/\(cleanChild)" }
        return "/\(cleanBase)/\(cleanChild)"
    }

    private func createMobileMkdir() {
        let tid = effectiveTargetId
        guard !tid.isEmpty, remoteReady, !remoteLoading, activeIsMobile, let tok = account?.token, !tok.isEmpty else { return }
        let request = remoteRequestId
        let hub = effectiveHubHttp
        guard let safe = qSanitizeRemoteFilename(mkdirName) else {
            account?.showToast("文件夹名称不合法")
            return
        }
        mkdirBusy = true
        let targetPath = joinMobilePath(base: remoteDir, child: safe)
        Task {
            do {
                try await MobileFileAgent.mkdirRemoteMobile(
                    hubHttp: hub,
                    token: tok,
                    targetDeviceId: tid,
                    path: targetPath
                )
                await MainActor.run {
                    mkdirBusy = false
                    account?.showToast("已新建文件夹「\(safe)」")
                    if request == remoteRequestId, effectiveTargetId == tid {
                        mkdirOpen = false
                        mkdirName = ""
                        loadRemoteDir(remoteDir)
                    }
                }
            } catch {
                await MainActor.run {
                    mkdirBusy = false
                    account?.showToast("新建失败：\(error.localizedDescription)")
                }
            }
        }
    }

    private func deleteMobileEntry(_ entry: RemoteDirEntry) {
        let tid = effectiveTargetId
        guard !tid.isEmpty, remoteReady, !remoteLoading, activeIsMobile, let tok = account?.token, !tok.isEmpty else { return }
        let request = remoteRequestId
        let hub = effectiveHubHttp
        let targetPath = joinMobilePath(base: remoteDir, child: entry.name)
        busyTransferKey = "del:\(entry.name)"
        Task {
            do {
                try await MobileFileAgent.deleteRemoteMobileFile(
                    hubHttp: hub,
                    token: tok,
                    targetDeviceId: tid,
                    path: targetPath
                )
                await MainActor.run {
                    busyTransferKey = nil
                    account?.showToast("已删除「\(entry.name)」")
                    if request == remoteRequestId, effectiveTargetId == tid {
                        confirmDeleteName = nil
                        loadRemoteDir(remoteDir)
                    }
                }
            } catch {
                await MainActor.run {
                    busyTransferKey = nil
                    account?.showToast("删除失败：\(error.localizedDescription)")
                }
            }
        }
    }

    private func downloadRemoteEntry(_ entry: RemoteDirEntry, saveToCurrentLocalDir: Bool) {
        let tid = effectiveTargetId
        guard !tid.isEmpty, remoteReady, !remoteLoading, busyTransferKey == nil, pausedTransferContext == nil else { return }
        let request = remoteRequestId
        let toolsReceipt = bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
        let deviceLabel = activeDeviceLabel
        let hub = effectiveHubWs
        let relay = effectiveForceRelay
        guard let safeName = qSanitizeRemoteFilename(entry.name) else {
            account?.showToast("检测到不安全的远端文件名")
            return
        }

        let destUrl: URL
        if saveToCurrentLocalDir && !localDir.isEmpty {
            destUrl = URL(fileURLWithPath: localDir).appendingPathComponent(safeName)
        } else {
            let panel = NSSavePanel()
            panel.nameFieldStringValue = safeName
            panel.canCreateDirectories = true
            guard panel.runModal() == .OK, let picked = panel.url else { return }
            destUrl = picked
        }

        guard request == remoteRequestId, effectiveTargetId == tid, remoteReady,
              bridge.isToolsRequestCurrent(toolsReceipt) else { return }
        let remotePath = activeIsMobile
            ? joinMobilePath(base: remoteDir, child: safeName)
            : joinDesktopPath(base: remoteDir, child: safeName)
        let recId = "dl_\(UUID().uuidString.prefix(8))"
        addRecord(direction: "download", fileName: safeName, status: "running", detail: "正在下载至 \(destUrl.deletingLastPathComponent().lastPathComponent)", id: recId)
        busyTransferKey = "dl:\(entry.name)"
        let owner = TransferContext(targetId: tid, hubWs: hub, forceRelay: relay, remotePath: remotePath,
                                    localPath: destUrl.path, direction: "download", name: safeName,
                                    recordId: recId, authGeneration: transferAuthGeneration, toolsReceipt: toolsReceipt,
                                    deviceLabel: deviceLabel, directory: remoteDir, mobile: activeIsMobile, remaining: [])
        activeTransferContext = owner

        Task {
            do {
                let rc = try await bridge.downloadRemoteFile(
                    hubUrl: owner.hubWs,
                    targetId: owner.targetId,
                    remotePath: owner.remotePath,
                    localPath: owner.localPath,
                    forceRelay: owner.forceRelay, receipt: owner.toolsReceipt
                )
                if rc == -2 {
                    await MainActor.run {
                        guard bridge.isToolsRequestCurrent(owner.toolsReceipt) else { return }
                        busyTransferKey = nil
                        if transferAuthGeneration == owner.authGeneration {
                            pausedTransferContext = owner
                            updateRecord(id: recId, status: "paused", detail: "已暂停下载")
                        } else {
                            activeTransferContext = nil
                            updateRecord(id: recId, status: "error", detail: "账号已变更，请重新发起传输")
                        }
                    }
                    return
                }
                let bytes = UInt64(max(0, rc))
                await MainActor.run {
                    guard bridge.isToolsRequestCurrent(owner.toolsReceipt) else { return }
                    busyTransferKey = nil
                    updateRecord(id: recId, status: "done", detail: "已保存 (\(qFormatBytes(bytes)))")
                    account?.showToast("已下载「\(safeName)」")
                    account?.pushNotice(title: "文件下载完成", detail: "\(deviceLabel) → \(safeName)", tone: "ok")
                    activeTransferContext = nil
                    if !localDir.isEmpty { loadLocalDir(localDir) }
                }
            } catch {
                await MainActor.run {
                    guard bridge.isToolsRequestCurrent(owner.toolsReceipt) else { return }
                    busyTransferKey = nil
                    recordLocalFilePermissionWarningIfNeeded(error, path: destUrl.path)
                    updateRecord(id: recId, status: "error", detail: error.localizedDescription)
                    activeTransferContext = nil
                    if request == remoteRequestId, effectiveTargetId == tid {
                        remoteError = "下载失败：\(error.localizedDescription)"
                    } else {
                        account?.showToast("下载失败：\(error.localizedDescription)")
                    }
                }
            }
        }
    }

    private func pickFilesAndUpload() {
        guard remoteReady, !remoteLoading, busyTransferKey == nil, pausedTransferContext == nil else { return }
        let request = remoteRequestId
        let target = effectiveTargetId
        let toolsReceipt = bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = true
        guard panel.runModal() == .OK, !panel.urls.isEmpty else { return }
        guard request == remoteRequestId, target == effectiveTargetId,
              bridge.isToolsRequestCurrent(toolsReceipt) else {
            account?.showToast("目标或目录已变更，请重新选择文件")
            return
        }
        uploadLocalFiles(panel.urls, receipt: toolsReceipt)
    }

    private func uploadSelectedLocalFiles() {
        let urls = localSelectedNames.map { URL(fileURLWithPath: localDir).appendingPathComponent($0) }
        guard !urls.isEmpty else { return }
        uploadLocalFiles(urls)
    }

    private func uploadLocalFiles(_ urls: [URL], continuing previous: TransferContext? = nil, receipt: ToolRequestReceipt? = nil) {
        let tid = previous?.targetId ?? effectiveTargetId
        let auth = previous?.authGeneration ?? transferAuthGeneration
        let toolsReceipt = previous?.toolsReceipt ?? receipt ?? bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
        guard !tid.isEmpty, auth == transferAuthGeneration, bridge.isToolsRequestCurrent(toolsReceipt) else { return }
        guard busyTransferKey == nil, pausedTransferContext == nil else {
            account?.showToast("请先恢复或取消当前传输")
            return
        }
        if case nil = previous {
            guard isTargetOnline, remoteReady, !remoteLoading else {
                account?.showToast("请先完成远端目录读取")
                return
            }
        }
        let request = remoteRequestId
        let isMob = previous?.mobile ?? activeIsMobile
        let targetRemoteDir = previous?.directory ?? remoteDir
        let deviceLabel = previous?.deviceLabel ?? activeDeviceLabel
        let hub = previous?.hubWs ?? effectiveHubWs
        let relay = previous?.forceRelay ?? effectiveForceRelay
        busyTransferKey = "up:pending"
        Task {
            for (index, srcUrl) in urls.enumerated() {
                guard await MainActor.run(body: { auth == transferAuthGeneration && bridge.isToolsRequestCurrent(toolsReceipt) }) else {
                    await MainActor.run { account?.showToast("账号已变更，剩余文件未发送") }
                    break
                }
                var isDir: ObjCBool = false
                guard FileManager.default.fileExists(atPath: srcUrl.path, isDirectory: &isDir), !isDir.boolValue else {
                    continue
                }
                guard let safeName = qSanitizeRemoteFilename(srcUrl.lastPathComponent) else { continue }
                let recId = "up_\(UUID().uuidString.prefix(8))"
                await MainActor.run {
                    busyTransferKey = "up:\(srcUrl.path)"
                    addRecord(direction: "upload", fileName: safeName, status: "running", detail: "正在上传至 \(deviceLabel)", id: recId, deviceName: deviceLabel)
                }
                do {
                    let remoteDest: String
                    if isMob {
                        remoteDest = joinMobilePath(base: targetRemoteDir, child: safeName)
                    } else {
                        remoteDest = (targetRemoteDir.trimmingCharacters(in: .whitespaces).uppercased() == "DRIVES")
                            ? safeName
                            : joinDesktopPath(base: targetRemoteDir, child: safeName)
                    }
                    let owner = TransferContext(targetId: tid, hubWs: hub, forceRelay: relay, remotePath: remoteDest,
                                                localPath: srcUrl.path, direction: "upload", name: safeName,
                                                recordId: recId, authGeneration: auth, toolsReceipt: toolsReceipt, deviceLabel: deviceLabel,
                                                directory: targetRemoteDir, mobile: isMob,
                                                remaining: Array(urls.dropFirst(index + 1)))
                    await MainActor.run { activeTransferContext = owner }
                    let rc = try await bridge.uploadLocalFile(
                        hubUrl: owner.hubWs, targetId: owner.targetId,
                        localPath: owner.localPath, remotePath: owner.remotePath,
                        forceRelay: owner.forceRelay, receipt: owner.toolsReceipt
                    )
                    if rc == -2 {
                        await MainActor.run {
                            guard bridge.isToolsRequestCurrent(toolsReceipt) else { return }
                            if auth == transferAuthGeneration {
                                pausedTransferContext = owner
                                updateRecord(id: recId, status: "paused", detail: "已暂停上传")
                            } else {
                                activeTransferContext = nil
                                updateRecord(id: recId, status: "error", detail: "账号已变更，请重新发起传输")
                            }
                        }
                        break
                    }
                    let bytes = UInt64(max(0, rc))
                    await MainActor.run {
                        guard bridge.isToolsRequestCurrent(toolsReceipt) else { return }
                        updateRecord(id: recId, status: "done", detail: "上传完成 (\(qFormatBytes(bytes)))")
                        account?.showToast("已发送「\(safeName)」至 \(deviceLabel)")
                        account?.pushNotice(title: "文件上传完成", detail: "\(safeName) → \(deviceLabel)", tone: "ok")
                        activeTransferContext = nil
                    }
                } catch {
                    await MainActor.run {
                        guard bridge.isToolsRequestCurrent(toolsReceipt) else { return }
                        recordLocalFilePermissionWarningIfNeeded(error, path: srcUrl.path)
                        updateRecord(id: recId, status: "error", detail: error.localizedDescription)
                        activeTransferContext = nil
                        if request == remoteRequestId, effectiveTargetId == tid {
                            remoteError = "上传失败：\(error.localizedDescription)"
                        } else {
                            account?.showToast("上传失败：\(error.localizedDescription)")
                        }
                    }
                }
            }
            await MainActor.run {
                guard bridge.isToolsRequestCurrent(toolsReceipt) else { return }
                busyTransferKey = nil
                if request == remoteRequestId, effectiveTargetId == tid, remoteDir == targetRemoteDir {
                    if pausedTransferContext == nil {
                        localSelectedNames.removeAll()
                        loadRemoteDir(targetRemoteDir)
                    }
                }
            }
        }
    }

    private func canResume(_ ctx: TransferContext) -> Bool {
        effectiveTargetId == ctx.targetId && effectiveHubWs == ctx.hubWs
            && effectiveForceRelay == ctx.forceRelay && isTargetOnline
            && ctx.authGeneration == transferAuthGeneration && bridge.isToolsRequestCurrent(ctx.toolsReceipt)
    }

    private func resumePausedTransfer(_ ctx: TransferContext) {
        guard canResume(ctx), busyTransferKey == nil else { return }
        let request = remoteRequestId
        pausedTransferContext = nil
        activeTransferContext = ctx
        busyTransferKey = "resume:\(ctx.name)"
        Task {
            do {
                let result: Int64
                if ctx.direction == "download" {
                    result = try await bridge.downloadRemoteFile(
                        hubUrl: ctx.hubWs, targetId: ctx.targetId,
                        remotePath: ctx.remotePath, localPath: ctx.localPath, forceRelay: ctx.forceRelay, receipt: ctx.toolsReceipt
                    )
                } else {
                    result = try await bridge.uploadLocalFile(
                        hubUrl: ctx.hubWs, targetId: ctx.targetId,
                        localPath: ctx.localPath, remotePath: ctx.remotePath, forceRelay: ctx.forceRelay, receipt: ctx.toolsReceipt
                    )
                }
                await MainActor.run {
                    guard bridge.isToolsRequestCurrent(ctx.toolsReceipt) else { return }
                    busyTransferKey = nil
                    if result == -2 && ctx.authGeneration == transferAuthGeneration {
                        pausedTransferContext = ctx
                        updateRecord(id: ctx.recordId, status: "paused", detail: "已暂停")
                    } else if result >= 0 {
                        activeTransferContext = nil
                        updateRecord(id: ctx.recordId, status: "done", detail: "续传完成")
                        account?.showToast("已完成续传「\(ctx.name)」")
                        if !ctx.remaining.isEmpty, ctx.authGeneration == transferAuthGeneration {
                            uploadLocalFiles(ctx.remaining, continuing: ctx)
                        } else if !ctx.remaining.isEmpty {
                            account?.showToast("账号已变更，剩余文件未发送")
                        }
                    } else {
                        activeTransferContext = nil
                        updateRecord(id: ctx.recordId, status: "error", detail: "账号已变更")
                    }
                }
            } catch {
                await MainActor.run {
                    guard bridge.isToolsRequestCurrent(ctx.toolsReceipt) else { return }
                    busyTransferKey = nil
                    activeTransferContext = nil
                    pausedTransferContext = ctx.authGeneration == transferAuthGeneration ? ctx : nil
                    updateRecord(id: ctx.recordId, status: "error", detail: error.localizedDescription)
                    account?.showToast("恢复失败：\(error.localizedDescription)")
                    if request == remoteRequestId, effectiveTargetId == ctx.targetId {
                        remoteError = error.localizedDescription
                    }
                }
            }
        }
    }

    private func handleDropProviders(_ providers: [NSItemProvider]) -> Bool {
        let fileProviders = providers.filter { $0.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) }
        guard !fileProviders.isEmpty, remoteReady, !remoteLoading, busyTransferKey == nil else { return false }
        let request = remoteRequestId
        let target = effectiveTargetId
        let toolsReceipt = bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
        Task { @MainActor in
            var urls: [URL] = []
            for provider in fileProviders {
                let url: URL? = await withCheckedContinuation { continuation in
                    provider.loadItem(forTypeIdentifier: UTType.fileURL.identifier, options: nil) { item, _ in
                        let value = (item as? URL) ?? (item as? Data).flatMap { URL(dataRepresentation: $0, relativeTo: nil) }
                        continuation.resume(returning: value)
                    }
                }
                if let url, url.isFileURL { urls.append(url) }
            }
            guard request == remoteRequestId, target == effectiveTargetId,
                  bridge.isToolsRequestCurrent(toolsReceipt) else {
                account?.showToast("目标或目录已变更，请重新拖入文件")
                return
            }
            if !urls.isEmpty { uploadLocalFiles(urls, receipt: toolsReceipt) }
        }
        return true
    }

    private func addRecord(direction: String, fileName: String, status: String, detail: String, id: String, deviceName: String? = nil) {
        let df = DateFormatter()
        df.dateFormat = "HH:mm"
        let rec = MacTransferRecord(
            id: id,
            direction: direction,
            fileName: fileName,
            deviceName: deviceName ?? activeDeviceLabel,
            status: status,
            detail: detail,
            time: df.string(from: Date())
        )
        transfers.insert(rec, at: 0)
        if transfers.count > 12 {
            transfers = Array(transfers.prefix(12))
        }
    }

    private func updateRecord(id: String, status: String, detail: String) {
        if let idx = transfers.firstIndex(where: { $0.id == id }) {
            transfers[idx].status = status
            transfers[idx].detail = detail
        }
    }
}

/// AppKit horizontal scroll container supporting vertical mouse wheel translation & click-and-drag panning.
private final class MacWheelDragScrollView: NSScrollView {
    override func scrollWheel(with event: NSEvent) {
        guard let docView = documentView else {
            super.scrollWheel(with: event)
            return
        }
        let maxX = max(0, docView.frame.width - contentView.bounds.width)
        guard maxX > 0.5 else {
            super.scrollWheel(with: event)
            return
        }
        if abs(event.scrollingDeltaY) > abs(event.scrollingDeltaX) && abs(event.scrollingDeltaY) > 0.01 {
            let step = event.hasPreciseScrollingDeltas ? event.scrollingDeltaY : event.scrollingDeltaY * 18.0
            let nextX = max(0, min(maxX, contentView.bounds.origin.x - step))
            contentView.scroll(to: NSPoint(x: nextX, y: contentView.bounds.origin.y))
            reflectScrolledClipView(contentView)
            return
        }
        super.scrollWheel(with: event)
    }
}

private struct MacHorizontalDragWheelScrollView<Content: View>: NSViewRepresentable {
    let content: Content

    init(@ViewBuilder content: () -> Content) {
        self.content = content()
    }

    final class Coordinator: NSObject {
        weak var scrollView: MacWheelDragScrollView?
        var hostingView: NSHostingView<Content>?
        var monitor: Any?
        var isTracking = false
        var didDrag = false
        var pushedClosedHand = false
        var startWindowX: CGFloat = 0
        var startOriginX: CGFloat = 0

        func installMonitorIfNeeded() {
            guard monitor == nil else { return }
            monitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .leftMouseDragged, .leftMouseUp]) { [weak self] event in
                guard let self, let sv = self.scrollView else { return event }
                switch event.type {
                case .leftMouseDown:
                    guard let win = sv.window, event.window === win else { return event }
                    let docWidth = sv.documentView?.frame.width ?? 0
                    guard docWidth > sv.contentView.bounds.width + 0.5 else { return event }
                    let pt = sv.convert(event.locationInWindow, from: nil)
                    guard sv.bounds.contains(pt) else { return event }
                    self.isTracking = true
                    self.didDrag = false
                    self.startWindowX = event.locationInWindow.x
                    self.startOriginX = sv.contentView.bounds.origin.x
                    return event
                case .leftMouseDragged:
                    guard self.isTracking else { return event }
                    let dx = event.locationInWindow.x - self.startWindowX
                    if !self.didDrag && abs(dx) > 4 {
                        self.didDrag = true
                        if !self.pushedClosedHand {
                            NSCursor.closedHand.push()
                            self.pushedClosedHand = true
                        }
                    }
                    if self.didDrag {
                        let docWidth = sv.documentView?.frame.width ?? 0
                        let maxX = max(0, docWidth - sv.contentView.bounds.width)
                        let targetX = max(0, min(maxX, self.startOriginX - dx))
                        sv.contentView.scroll(to: NSPoint(x: targetX, y: sv.contentView.bounds.origin.y))
                        sv.reflectScrolledClipView(sv.contentView)
                        return nil
                    }
                    return event
                case .leftMouseUp:
                    guard self.isTracking else { return event }
                    self.isTracking = false
                    if self.pushedClosedHand {
                        NSCursor.pop()
                        self.pushedClosedHand = false
                    }
                    if self.didDrag {
                        self.didDrag = false
                        return nil
                    }
                    return event
                default:
                    return event
                }
            }
        }

        func removeMonitor(popCursor: Bool) {
            if popCursor && pushedClosedHand {
                NSCursor.pop()
                pushedClosedHand = false
            }
            if let m = monitor {
                NSEvent.removeMonitor(m)
                monitor = nil
            }
        }

        deinit {
            removeMonitor(popCursor: false)
        }
    }

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeNSView(context: Context) -> MacWheelDragScrollView {
        let sv = MacWheelDragScrollView()
        sv.hasHorizontalScroller = false
        sv.hasVerticalScroller = false
        sv.drawsBackground = false
        sv.borderType = .noBorder
        sv.autohidesScrollers = true
        sv.horizontalScrollElasticity = .allowed
        sv.verticalScrollElasticity = .none

        let hv = NSHostingView(rootView: content)
        let fit = hv.fittingSize
        hv.frame = CGRect(x: 0, y: 0, width: max(1, fit.width), height: max(32, fit.height))
        sv.documentView = hv

        context.coordinator.scrollView = sv
        context.coordinator.hostingView = hv
        context.coordinator.installMonitorIfNeeded()
        return sv
    }

    func updateNSView(_ nsView: MacWheelDragScrollView, context: Context) {
        guard let hv = context.coordinator.hostingView else { return }
        hv.rootView = content
        let fit = hv.fittingSize
        let h = max(nsView.contentView.bounds.height, fit.height)
        let w = max(fit.width, nsView.contentView.bounds.width)
        if abs(hv.frame.width - w) > 0.5 || abs(hv.frame.height - h) > 0.5 {
            hv.frame = CGRect(x: 0, y: 0, width: w, height: h)
        }
        let maxX = max(0, hv.frame.width - nsView.contentView.bounds.width)
        if nsView.contentView.bounds.origin.x > maxX {
            nsView.contentView.scroll(to: NSPoint(x: maxX, y: nsView.contentView.bounds.origin.y))
            nsView.reflectScrolledClipView(nsView.contentView)
        }
    }

    static func dismantleNSView(_ nsView: MacWheelDragScrollView, coordinator: Coordinator) {
        coordinator.removeMonitor(popCursor: true)
    }
}
#endif
