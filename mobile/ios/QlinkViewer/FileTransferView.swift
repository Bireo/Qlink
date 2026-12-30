import CryptoKit
import SwiftUI
import UniformTypeIdentifiers
import UIKit

/// Apple-minimalist iOS File Transfer screen (works both as Dock tab "文件" and as an in-session sheet).
struct IOSFileTransferView: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject private var telemetryStore: QlinkTelemetryStore
    @State private var viewToolsReceipt: ToolRequestReceipt
    let hubHttp: String
    var authToken: String = ""
    let devices: [AccountDevice]
    let localDeviceId: String
    var lockedTargetId: String? = nil
    var lockedTargetName: String? = nil
    var onClose: (() -> Void)? = nil
    let onToast: (String) -> Void

    init(
        bridge: QlinkBridge,
        hubHttp: String,
        authToken: String = "",
        devices: [AccountDevice],
        localDeviceId: String,
        lockedTargetId: String? = nil,
        lockedTargetName: String? = nil,
        onClose: (() -> Void)? = nil,
        onToast: @escaping (String) -> Void
    ) {
        self.bridge = bridge
        self._telemetryStore = ObservedObject(wrappedValue: bridge.telemetryStore)
        self._viewToolsReceipt = State(initialValue: bridge.captureToolsRequestReceipt())
        self.hubHttp = hubHttp
        self.authToken = authToken
        self.devices = devices
        self.localDeviceId = localDeviceId
        self.lockedTargetId = lockedTargetId
        self.lockedTargetName = lockedTargetName
        self.onClose = onClose
        self.onToast = onToast
    }

    @State private var selectedTargetId: String = ""
    @State private var currentPath: String = "DESKTOP"
    @State private var resolvedPath: String = ""
    @State private var searchQuery: String = ""
    @State private var entries: [RemoteDirEntry] = []
    @State private var loading = false
    @State private var hasListedDirectory = false
    @State private var loadingMore = false
    @State private var nextCursor: UInt32 = 0
    @State private var hasMorePages = false
    @State private var skippedCount: UInt32 = 0
    @State private var errorKind: String = ""
    @State private var loadSeq: Int = 0
    @State private var busyText: String? = nil
    @State private var pausedTransfer: PausedIOSTransfer? = nil
    @State private var errorMsg: String? = nil
    @State private var permissionHint: String? = nil
    @State private var showCreateFolderAlert = false
    @State private var newFolderName: String = ""
    private struct FileActionOwner: Equatable {
        let target: String
        let path: String
    }
    private struct PendingDelete {
        let owner: FileActionOwner
        let entry: RemoteDirEntry
    }
    private var actionOwner: FileActionOwner { FileActionOwner(target: activeDeviceId, path: resolvedPath) }
    @State private var pendingDeleteEntry: PendingDelete? = nil
    @State private var pendingCreateOwner: FileActionOwner?
    @State private var pendingUploadOwner: FileActionOwner?

    private struct PausedIOSTransfer: Equatable {
        let direction: String // "download" | "upload"
        let targetId: String
        let name: String
        let remotePath: String
        let localPath: String
        let finalLocalURL: URL?
        let doneBytes: UInt64
        let totalBytes: UInt64
        let deleteLocalOnSuccess: Bool
    }
    @State private var subTab = 0 // 0=远程电脑 1=本地已下载
    @State private var showFileImporter = false
    @State private var shareURL: URL? = nil
    @State private var localFiles: [URL] = []

    private let brandBlue = Color(red: 0.0, green: 0.478, blue: 1.0)
    private let bgCanvas = Color(red: 0.961, green: 0.961, blue: 0.969)
    private let textPrimary = Color(red: 0.114, green: 0.114, blue: 0.122)
    private let textSecondary = Color(red: 0.431, green: 0.431, blue: 0.451)

    private var onlineComputers: [AccountDevice] {
        devices.filter { $0.device_id != localDeviceId && $0.online }
    }

    private var activeDeviceId: String {
        if let locked = lockedTargetId, !locked.isEmpty { return locked }
        if !selectedTargetId.isEmpty, onlineComputers.contains(where: { $0.device_id == selectedTargetId }) {
            return selectedTargetId
        }
        return ""
    }

    private var activeDevice: AccountDevice? {
        devices.first(where: { $0.device_id == activeDeviceId })
    }

    private var isActiveTargetMobile: Bool {
        guard let dev = activeDevice else { return false }
        return MobileFileAgent.isMobileOs(dev.os_name)
    }

    private var isActiveTargetIOS: Bool {
        let lower = (activeDevice?.os_name ?? "").lowercased()
        return lower.contains("ios") || lower.contains("iphone") || lower.contains("ipad")
    }

    private func isDeviceMobile(_ deviceId: String) -> Bool {
        guard let dev = devices.first(where: { $0.device_id == deviceId }) else { return false }
        return MobileFileAgent.isMobileOs(dev.os_name)
    }

    private var filteredEntries: [RemoteDirEntry] {
        let q = searchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else { return entries }
        let isMobile = isActiveTargetMobile
        let normQ = isMobile ? q.replacingOccurrences(of: "\\", with: "/") : q.replacingOccurrences(of: "/", with: "\\")
        return entries.filter { entry in
            entry.name.localizedCaseInsensitiveContains(q) ||
                joinRemotePath(base: resolvedPath, name: entry.name, isMobile: isMobile).localizedCaseInsensitiveContains(normQ)
        }
    }

    private var activeDeviceName: String {
        if let n = lockedTargetName, !n.isEmpty { return n }
        return activeDevice?.displayLabel ?? activeDeviceId
    }

    private var downloadsDir: URL {
        let dir = MobileFileAgent.documentsRoot().appendingPathComponent("QlinkDownloads", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    var body: some View {
        GeometryReader { ftGeo in
            let isPadDualPane = QlinkOrientationManager.isPad && ftGeo.size.width > ftGeo.size.height && ftGeo.size.width >= 900
            ZStack {
                bgCanvas.ignoresSafeArea()
                VStack(spacing: 0) {
                // Header
                HStack(spacing: 10) {
                    Text("文件传输")
                        .font(.system(size: onClose == nil ? (QlinkOrientationManager.isPad ? 30 : 28) : 20, weight: .bold))
                        .foregroundStyle(textPrimary)
                    Spacer()
                    if (isPadDualPane || subTab == 0) && !activeDeviceId.isEmpty {
                        AdaptiveGlassContainer(spacing: 8) {
                            HStack(spacing: 8) {
                                if isActiveTargetMobile {
                                    Button {
                                        newFolderName = ""
                                        pendingCreateOwner = actionOwner
                                        showCreateFolderAlert = true
                                    } label: {
                                        Image(systemName: "folder.badge.plus")
                                            .font(.system(size: 14, weight: .semibold))
                                            .foregroundStyle(brandBlue)
                                            .frame(width: 34, height: 34)
                                            .liquidGlassCircle()
                                    }
                                    .buttonStyle(.plain)
                                    .disabled(busyText != nil)
                                }
                                Button {
                                    pendingUploadOwner = actionOwner
                                    showFileImporter = true
                                } label: {
                                    Label("上传", systemImage: "arrow.up.doc")
                                        .font(.footnote.weight(.semibold))
                                        .foregroundStyle(.white)
                                        .padding(.horizontal, 12)
                                        .padding(.vertical, 7)
                                        .background(brandBlue, in: Capsule())
                                }
                                .buttonStyle(AppleSpringButtonStyle())
                                .disabled(busyText != nil)
                            }
                        }
                    }
                    if let onClose {
                        Button(action: onClose) {
                            Image(systemName: "xmark")
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(textPrimary)
                                .frame(width: 32, height: 32)
                                .liquidGlassCircle()
                        }
                        .buttonStyle(.plain)
                    } else {
                        Button {
                            if isPadDualPane {
                                refreshLocalFiles()
                                Task { await loadRemoteDir(currentPath) }
                            } else if subTab == 0 {
                                Task { await loadRemoteDir(currentPath) }
                            } else {
                                refreshLocalFiles()
                            }
                        } label: {
                            Image(systemName: "arrow.clockwise")
                                .font(.system(size: 14, weight: .semibold))
                                .foregroundStyle(textPrimary)
                                .frame(width: 34, height: 34)
                                .liquidGlassCircle()
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, QlinkOrientationManager.isPad ? 24 : 16)
                .padding(.top, onClose == nil ? 12 : 16)
                .padding(.bottom, 10)

                // Segmented Switch on iPhone & iPad Portrait (hidden in iPad Landscape Dual-Pane)
                if !isPadDualPane {
                    HStack(spacing: 4) {
                        segmentPill("远程设备", active: subTab == 0) { subTab = 0 }
                        segmentPill("本地文件 (\(localFiles.count))", active: subTab == 1) {
                            refreshLocalFiles()
                            subTab = 1
                        }
                    }
                    .padding(3)
                    .background(Color.black.opacity(0.06), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .padding(.horizontal, QlinkOrientationManager.isPad ? 24 : 16)
                    .padding(.bottom, 10)
                }

            if bridge.isToolsRequestCurrent(viewToolsReceipt), let prog = telemetryStore.activeFileTransfer, (prog.state == "running" || busyText != nil) {
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 8) {
                        ProgressView().scaleEffect(0.8)
                        Text("\(prog.direction == "upload" ? "上传中" : "下载中") · \(prog.name.isEmpty ? (busyText ?? "") : prog.name)")
                            .font(.footnote.weight(.semibold))
                            .foregroundStyle(textPrimary)
                            .lineLimit(1)
                        Spacer()
                        Button {
                            bridge.pauseFileTransfer(prog)
                        } label: {
                            Label("暂停", systemImage: "pause.fill")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 4)
                                .background(Color.orange, in: Capsule())
                        }
                        .buttonStyle(.plain)
                        .disabled(prog.toolsGeneration == nil || prog.state != "running")
                    }
                    ProgressView(value: prog.fraction)
                        .tint(brandBlue)
                    HStack {
                        let pct = Int((prog.fraction * 100.0).rounded())
                        Text("\(pct)% · \(formatBytes(prog.doneBytes)) / \(prog.totalBytes > 0 ? formatBytes(prog.totalBytes) : "...")")
                            .font(.caption2.monospacedDigit())
                            .foregroundStyle(textSecondary)
                        Spacer()
                        if prog.speedBps > 0 {
                            Text("\(formatBytes(prog.speedBps))/s")
                                .font(.caption2.monospacedDigit().weight(.semibold))
                                .foregroundStyle(brandBlue)
                        }
                    }
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(
                    RoundedRectangle(cornerRadius: 14, style: .continuous)
                        .fill(Color.white)
                        .shadow(color: Color.black.opacity(0.04), radius: 6, y: 2)
                )
                .padding(.horizontal, 16)
                .padding(.bottom, 8)
            } else if let paused = pausedTransfer, paused.targetId == activeDeviceId {
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 8) {
                        Image(systemName: "pause.circle.fill")
                            .foregroundStyle(Color.orange)
                        Text("已暂停 · \(paused.name)")
                            .font(.footnote.weight(.semibold))
                            .foregroundStyle(textPrimary)
                            .lineLimit(1)
                        Spacer()
                        Button {
                            Task { await resumePausedTransfer(paused) }
                        } label: {
                            Label("继续", systemImage: "play.fill")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 4)
                                .background(brandBlue, in: Capsule())
                        }
                        .buttonStyle(.plain)
                        Button {
                            if paused.direction == "download" || paused.deleteLocalOnSuccess {
                                try? FileManager.default.removeItem(atPath: paused.localPath)
                            }
                            pausedTransfer = nil
                            bridge.activeFileTransfer = nil
                        } label: {
                            Image(systemName: "xmark.circle.fill")
                                .foregroundStyle(textSecondary)
                        }
                        .buttonStyle(.plain)
                    }
                    let frac = paused.totalBytes > 0 ? min(1.0, Double(paused.doneBytes) / Double(paused.totalBytes)) : 0
                    ProgressView(value: frac)
                        .tint(Color.orange)
                    Text("已保留进度 \(Int((frac * 100).rounded()))%（\(formatBytes(paused.doneBytes)) / \(paused.totalBytes > 0 ? formatBytes(paused.totalBytes) : "...")），点击继续断点续传")
                        .font(.caption2.monospacedDigit())
                        .foregroundStyle(textSecondary)
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(
                    RoundedRectangle(cornerRadius: 14, style: .continuous)
                        .fill(Color.white)
                        .shadow(color: Color.black.opacity(0.04), radius: 6, y: 2)
                )
                .padding(.horizontal, 16)
                .padding(.bottom, 8)
            } else if let busy = busyText {
                HStack(spacing: 8) {
                    ProgressView().scaleEffect(0.85)
                    Text(busy)
                        .font(.footnote.weight(.medium))
                        .foregroundStyle(brandBlue)
                    Spacer()
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 9)
                .background(brandBlue.opacity(0.10), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .padding(.horizontal, 16)
                .padding(.bottom, 8)
            }

                if isPadDualPane {
                    HStack(alignment: .top, spacing: 18) {
                        VStack(alignment: .leading, spacing: 6) {
                            HStack(spacing: 6) {
                                Image(systemName: "desktopcomputer")
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(brandBlue)
                                Text("远程设备文件")
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(textSecondary)
                            }
                            .padding(.horizontal, 18)
                            remoteBrowserBody
                        }
                        .frame(maxWidth: .infinity, maxHeight: .infinity)

                        VStack(alignment: .leading, spacing: 6) {
                            HStack(spacing: 6) {
                                Image(systemName: "folder.fill")
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(brandBlue)
                                Text("本机已下载 (\(localFiles.count))")
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(textSecondary)
                            }
                            .padding(.horizontal, 18)
                            localFilesList
                        }
                        .frame(width: min(390, ftGeo.size.width * 0.36))
                        .frame(maxHeight: .infinity)
                    }
                    .padding(.horizontal, 8)
                } else if subTab == 1 {
                    localFilesList
                } else {
                    remoteBrowserBody
                }
                }
                .frame(maxWidth: isPadDualPane ? 1280 : (QlinkOrientationManager.isPad ? 860 : .infinity))
                .frame(maxWidth: .infinity)
            }
        }
        .onAppear {
            refreshLocalFiles()
            if !activeDeviceId.isEmpty {
                if resolvedPath.isEmpty {
                    currentPath = isActiveTargetMobile ? "/" : "DESKTOP"
                }
                Task { await loadRemoteDir(currentPath) }
            }
        }
        .onChange(of: devices.count) { _ in
            if !selectedTargetId.isEmpty && !onlineComputers.contains(where: { $0.device_id == selectedTargetId }) {
                loadSeq += 1
                hasListedDirectory = false
                selectedTargetId = ""
                entries = []
                resolvedPath = ""
                searchQuery = ""
                errorMsg = nil
                permissionHint = nil
            }
        }
        .alert("新建文件夹", isPresented: $showCreateFolderAlert) {
            TextField("请输入文件夹名称", text: $newFolderName)
            Button("取消", role: .cancel) { newFolderName = "" }
            Button("创建") {
                let name = newFolderName
                newFolderName = ""
                let owner = pendingCreateOwner
                Task { guard owner == actionOwner else { return }; await createRemoteMobileFolder(name) }
            }
        } message: {
            Text("将在「\(resolvedPath.isEmpty ? "/" : resolvedPath)」下创建新文件夹")
        }
        .alert(
            "确认删除",
            isPresented: Binding(
                get: { pendingDeleteEntry != nil },
                set: { if !$0 { pendingDeleteEntry = nil } }
            ),
            presenting: pendingDeleteEntry
        ) { request in
            Button("取消", role: .cancel) { pendingDeleteEntry = nil }
            Button("删除", role: .destructive) {
                pendingDeleteEntry = nil
                Task { guard request.owner == actionOwner else { return }; await deleteRemoteMobileEntry(request.entry) }
            }
        } message: { request in
            Text("确定删除远程设备上的「\(request.entry.name)」吗？此操作不可撤销。")
        }
        .fileImporter(
            isPresented: $showFileImporter,
            allowedContentTypes: [.item],
            allowsMultipleSelection: false
        ) { result in
            switch result {
            case .success(let urls):
                guard let url = urls.first else { return }
                let owner = pendingUploadOwner
                Task { guard owner == actionOwner else { return }; await uploadFile(url) }
            case .failure(let err):
                onToast("选择文件失败: \(err.localizedDescription)")
            }
        }
        .sheet(item: Binding(
            get: { shareURL.map { IdentifiableURL(url: $0) } },
            set: { if $0 == nil { shareURL = nil } }
        )) { item in
            IOSShareSheet(items: [item.url])
        }
    }

    @ViewBuilder
    private var remoteBrowserBody: some View {
        if lockedTargetId == nil && onlineComputers.isEmpty {
            ScrollView(showsIndicators: false) {
                VStack(spacing: 12) {
                    Image(systemName: "folder.badge.questionmark")
                        .font(.system(size: 38))
                        .foregroundStyle(brandBlue)
                    Text("暂无在线设备")
                        .font(.headline)
                        .foregroundStyle(textPrimary)
                    Text("请先在电脑或另一台手机上登录 Qlink，即可在设备间高速互传文件")
                        .font(.footnote)
                        .foregroundStyle(textSecondary)
                        .multilineTextAlignment(.center)
                }
                .frame(maxWidth: .infinity)
                .padding(28)
                .background(Color.white, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
                .padding(.horizontal, 16)
                .padding(.top, 10)
            }
        } else {
            // Device Selector Chips: tap device name to select & browse, tap again to deselect
            if lockedTargetId == nil && !onlineComputers.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        ForEach(onlineComputers) { dev in
                            let sel = dev.device_id == activeDeviceId
                            let devIsMobile = MobileFileAgent.isMobileOs(dev.os_name)
                            Button {
                                UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                if sel {
                                    loadSeq += 1
                                    hasListedDirectory = false
                                    selectedTargetId = ""
                                    searchQuery = ""
                                    entries = []
                                    resolvedPath = ""
                                    errorMsg = nil
                                    permissionHint = nil
                                    loading = false
                                } else {
                                    hasListedDirectory = false
                                    let initialPath = devIsMobile ? "/" : "DESKTOP"
                                    selectedTargetId = dev.device_id
                                    currentPath = initialPath
                                    searchQuery = ""
                                    entries = []
                                    resolvedPath = ""
                                    errorMsg = nil
                                    permissionHint = nil
                                    Task { await loadRemoteDir(initialPath, clearExisting: true, overrideTargetId: dev.device_id) }
                                }
                            } label: {
                                HStack(spacing: 5) {
                                    Circle()
                                        .fill(sel ? Color(red: 0.53, green: 0.94, blue: 0.67) : Color.green)
                                        .frame(width: 6, height: 6)
                                    Image(systemName: devIsMobile ? "iphone" : "desktopcomputer")
                                        .font(.system(size: 11, weight: .semibold))
                                    Text(dev.displayLabel)
                                        .font(.caption.weight(.semibold))
                                }
                                .foregroundStyle(sel ? .white : textPrimary)
                                .padding(.horizontal, 12)
                                .padding(.vertical, 6)
                                .background(sel ? brandBlue : Color.white, in: Capsule())
                                .overlay(
                                    Capsule()
                                        .stroke(Color.black.opacity(sel ? 0 : 0.08), lineWidth: 0.5)
                                )
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    .padding(.horizontal, 16)
                }
                .padding(.bottom, 8)
            }

            if activeDeviceId.isEmpty {
                ScrollView(showsIndicators: false) {
                    VStack(spacing: 10) {
                        Image(systemName: "laptopcomputer.and.iphone")
                            .font(.system(size: 34))
                            .foregroundStyle(brandBlue)
                        Text("请选择一台在线设备")
                            .font(.headline)
                            .foregroundStyle(textPrimary)
                        Text("点击上方设备名称选中查看文件，支持电脑与手机双向互传")
                            .font(.footnote)
                            .foregroundStyle(textSecondary)
                            .multilineTextAlignment(.center)
                    }
                    .frame(maxWidth: .infinity)
                    .padding(28)
                    .background(Color.white, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
                    .padding(.horizontal, 16)
                    .padding(.top, 6)
                }
            } else {
                // Compact Capsule Search Bar (filter files or jump directly to remote path)
                HStack(spacing: 7) {
                    Image(systemName: "magnifyingglass")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(textSecondary)
                    TextField(
                        isActiveTargetMobile ? "搜索文件或输入路径 (如 /Download)" : "搜索文件或输入路径 (如 D:\\Work)",
                        text: $searchQuery
                    )
                        .font(.system(size: 13))
                        .foregroundStyle(textPrimary)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled(true)
                        .submitLabel(.search)
                        .onSubmit { submitPathSearch() }
                    if resolveSearchPath(searchQuery) != nil {
                        Button("前往") {
                            submitPathSearch()
                        }
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4)
                        .background(brandBlue, in: Capsule())
                        .buttonStyle(.plain)
                    }
                    if !searchQuery.isEmpty {
                        Button {
                            searchQuery = ""
                        } label: {
                            Image(systemName: "xmark.circle.fill")
                                .font(.system(size: 15))
                                .foregroundStyle(textSecondary.opacity(0.6))
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 12)
                .frame(height: 36)
                .background(Color.white, in: Capsule())
                .overlay(Capsule().stroke(Color.black.opacity(0.08), lineWidth: 0.5))
                .padding(.horizontal, 16)
                .padding(.bottom, 8)

                // Quick Location Shortcuts
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        if isActiveTargetMobile {
                            quickLocChip("根目录", "/", icon: "iphone")
                            if isActiveTargetIOS {
                                quickLocChip("下载", "/QlinkDownloads", icon: "arrow.down.circle")
                            } else {
                                quickLocChip("下载", "/Download", icon: "arrow.down.circle")
                                quickLocChip("相册", "/DCIM", icon: "photo")
                                quickLocChip("文档", "/Documents", icon: "doc.text")
                            }
                        } else {
                            quickLocChip("桌面", "DESKTOP", icon: "desktopcomputer")
                            quickLocChip("下载", "DOWNLOADS", icon: "arrow.down.circle")
                            quickLocChip("文档", "DOCUMENTS", icon: "doc.text")
                            quickLocChip("磁盘", "DRIVES", icon: "internaldrive")
                        }
                    }
                    .padding(.horizontal, 16)
                }
                .padding(.bottom, 8)

                // Current Path Bar + Parent Up
                HStack(spacing: 8) {
                    Button {
                        searchQuery = ""
                        navigateUp()
                    } label: {
                        Image(systemName: "chevron.left")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(brandBlue)
                            .frame(width: 28, height: 28)
                            .background(brandBlue.opacity(0.10), in: Circle())
                    }
                    .buttonStyle(.plain)
                    .disabled(
                        isActiveTargetMobile
                            ? (resolvedPath.isEmpty || resolvedPath == "/")
                            : (resolvedPath.isEmpty || resolvedPath == "DRIVES")
                    )

                    Text(resolvedPath.isEmpty ? activeDeviceName : resolvedPath)
                        .font(.caption.monospaced())
                        .foregroundStyle(textSecondary)
                        .lineLimit(1)
                        .truncationMode(.head)
                    Spacer()
                }
                .padding(.horizontal, 16)
                .padding(.bottom, 8)

                if let hint = permissionHint, isActiveTargetMobile {
                    HStack(spacing: 8) {
                        Image(systemName: "exclamationmark.shield.fill")
                            .foregroundStyle(.orange)
                        Text(hint)
                            .font(.caption)
                            .foregroundStyle(textPrimary)
                        Spacer()
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .background(Color.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .padding(.horizontal, 16)
                    .padding(.bottom, 8)
                } else if loading && entries.isEmpty {
                    Spacer()
                    ProgressView("正在读取 \(activeDeviceName)...")
                        .font(.footnote)
                    Spacer()
                } else if let err = errorMsg {
                    ScrollView(showsIndicators: false) {
                        VStack(spacing: 12) {
                            Image(systemName: errorKind == "permission_denied" ? "lock.shield" : (errorKind == "timeout" ? "wifi.exclamationmark" : "exclamationmark.triangle"))
                                .font(.system(size: 30))
                                .foregroundStyle(errorKind == "permission_denied" ? .red : .orange)
                            Text(err)
                                .font(.footnote)
                                .foregroundStyle(textSecondary)
                                .multilineTextAlignment(.center)
                            Button("重试") {
                                Task { await loadRemoteDir(currentPath) }
                            }
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 20)
                            .padding(.vertical, 8)
                            .background(brandBlue, in: Capsule())
                        }
                        .frame(maxWidth: .infinity)
                        .padding(24)
                        .background(Color.white, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                        .padding(.horizontal, 16)
                    }
                } else {
                    ScrollView(showsIndicators: false) {
                        LazyVStack(spacing: 0) {
                            if hasListedDirectory && filteredEntries.isEmpty {
                                VStack(spacing: 8) {
                                    Text(searchQuery.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "此文件夹为空" : "未找到匹配「\(searchQuery.trimmingCharacters(in: .whitespacesAndNewlines))」的文件")
                                        .font(.footnote)
                                        .foregroundStyle(textSecondary)
                                    if let direct = resolveSearchPath(searchQuery) {
                                        Button("按路径直接打开") {
                                            currentPath = direct
                                            searchQuery = ""
                                            Task { await loadRemoteDir(direct, clearExisting: true) }
                                        }
                                        .font(.footnote.weight(.semibold))
                                        .foregroundStyle(brandBlue)
                                    }
                                }
                                .padding(28)
                            } else {
                                ForEach(filteredEntries) { entry in
                                    HStack(spacing: 0) {
                                        Button {
                                            if entry.is_dir {
                                                let nextPath = joinRemotePath(base: resolvedPath, name: entry.name, isMobile: isActiveTargetMobile)
                                                searchQuery = ""
                                                currentPath = nextPath
                                                Task { await loadRemoteDir(nextPath, clearExisting: true) }
                                            } else {
                                                Task { await downloadEntry(entry) }
                                            }
                                        } label: {
                                            HStack(spacing: 12) {
                                                Image(systemName: entry.is_dir ? "folder.fill" : iconForFile(entry.name))
                                                    .font(.system(size: 20))
                                                    .foregroundStyle(entry.is_dir ? brandBlue : textSecondary)
                                                    .frame(width: 30)
                                                VStack(alignment: .leading, spacing: 2) {
                                                    Text(entry.name)
                                                        .font(.subheadline.weight(.medium))
                                                        .foregroundStyle(textPrimary)
                                                        .lineLimit(1)
                                                    if !entry.is_dir {
                                                        Text(formatBytes(entry.size))
                                                            .font(.caption2)
                                                            .foregroundStyle(textSecondary)
                                                    }
                                                }
                                                Spacer()
                                                Image(systemName: entry.is_dir ? "chevron.right" : "arrow.down.circle")
                                                    .font(.system(size: 14, weight: .medium))
                                                    .foregroundStyle(entry.is_dir ? textSecondary.opacity(0.6) : brandBlue)
                                            }
                                            .padding(.leading, 14)
                                            .padding(.trailing, isActiveTargetMobile ? 8 : 14)
                                            .padding(.vertical, 11)
                                            .frame(maxWidth: .infinity, alignment: .leading)
                                            .contentShape(Rectangle())
                                        }
                                        .buttonStyle(.plain)
                                        .disabled(busyText != nil)

                                        if isActiveTargetMobile {
                                            Button {
                                                pendingDeleteEntry = PendingDelete(owner: actionOwner, entry: entry)
                                            } label: {
                                                Image(systemName: "trash")
                                                    .font(.system(size: 13, weight: .medium))
                                                    .foregroundStyle(Color.red.opacity(0.78))
                                                    .frame(width: 34, height: 34)
                                            }
                                            .buttonStyle(.plain)
                                            .disabled(busyText != nil)
                                            .padding(.trailing, 6)
                                        }
                                    }
                                    .contextMenu {
                                        if entry.is_dir {
                                            Button {
                                                let nextPath = joinRemotePath(base: resolvedPath, name: entry.name, isMobile: isActiveTargetMobile)
                                                searchQuery = ""
                                                currentPath = nextPath
                                                Task { await loadRemoteDir(nextPath, clearExisting: true) }
                                            } label: {
                                                Label("打开", systemImage: "folder")
                                            }
                                        } else {
                                            Button {
                                                Task { await downloadEntry(entry) }
                                            } label: {
                                                Label("下载到本机", systemImage: "arrow.down.circle")
                                            }
                                        }
                                        if isActiveTargetMobile {
                                            Button(role: .destructive) {
                                                pendingDeleteEntry = PendingDelete(owner: actionOwner, entry: entry)
                                            } label: {
                                                Label("删除", systemImage: "trash")
                                            }
                                        }
                                    }

                                    if entry.id != filteredEntries.last?.id {
                                        Divider().padding(.leading, 56)
                                    } else if hasMorePages && !loadingMore {
                                        Color.clear
                                            .frame(height: 1)
                                            .onAppear {
                                                Task { await loadNextRemotePage() }
                                            }
                                    }
                                }
                                if loadingMore {
                                    HStack(spacing: 8) {
                                        ProgressView()
                                            .scaleEffect(0.8)
                                        Text("加载更多文件...")
                                            .font(.caption)
                                            .foregroundStyle(textSecondary)
                                    }
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 12)
                                }
                                if skippedCount > 0 {
                                    Text("已跳过 \(skippedCount) 个受保护系统项")
                                        .font(.caption2)
                                        .foregroundStyle(textSecondary)
                                        .frame(maxWidth: .infinity, alignment: .center)
                                        .padding(.vertical, 10)
                                }
                            }
                        }
                        .background(Color.white, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                        .padding(.horizontal, 16)
                        .padding(.bottom, 100)
                    }
                    .id("\(activeDeviceId)|\(resolvedPath)")
                }
            }
        }
    }

    private var localFilesList: some View {
        Group {
            if localFiles.isEmpty {
                ScrollView(showsIndicators: false) {
                    VStack(spacing: 10) {
                        Image(systemName: "tray")
                            .font(.system(size: 34))
                            .foregroundStyle(textSecondary)
                        Text("暂无已下载文件")
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(textSecondary)
                    }
                    .frame(maxWidth: .infinity)
                    .padding(32)
                    .background(Color.white, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                    .padding(.horizontal, 16)
                }
            } else {
                // Native iOS List with authentic left-swipe-to-delete (Req 1)
                List {
                    Section {
                        ForEach(localFiles, id: \.path) { url in
                            HStack(spacing: 12) {
                                Image(systemName: iconForFile(url.lastPathComponent))
                                    .font(.system(size: 20))
                                    .foregroundStyle(brandBlue)
                                    .frame(width: 28)
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(url.lastPathComponent)
                                        .font(.subheadline.weight(.medium))
                                        .foregroundStyle(textPrimary)
                                        .lineLimit(1)
                                    let sz = (try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0
                                    Text(formatBytes(UInt64(max(0, sz))))
                                        .font(.caption2)
                                        .foregroundStyle(textSecondary)
                                }
                                Spacer()
                                if !activeDeviceId.isEmpty {
                                    Button {
                                        Task { await uploadLocalDocumentFile(url) }
                                    } label: {
                                        Image(systemName: "arrow.up.circle")
                                            .font(.system(size: 16, weight: .medium))
                                            .foregroundStyle(brandBlue)
                                            .frame(width: 34, height: 34)
                                    }
                                    .buttonStyle(.plain)
                                    .disabled(busyText != nil)
                                }
                                Button {
                                    shareURL = url
                                } label: {
                                    Image(systemName: "square.and.arrow.up")
                                        .font(.system(size: 15, weight: .medium))
                                        .foregroundStyle(brandBlue)
                                        .frame(width: 34, height: 34)
                                }
                                .buttonStyle(.plain)
                            }
                            .padding(.vertical, 3)
                            .listRowBackground(Color.white)
                            .swipeActions(edge: .trailing, allowsFullSwipe: true) {
                                Button(role: .destructive) {
                                    deleteLocalFile(url)
                                } label: {
                                    Label("删除", systemImage: "trash")
                                }
                            }
                        }
                    }
                }
                .listStyle(.insetGrouped)
                .scrollContentBackground(.hidden)
                .background(Color.clear)
                .safeAreaInset(edge: .bottom) {
                    Color.clear.frame(height: 84)
                }
            }
        }
    }

    private func deleteLocalFile(_ url: URL) {
        do {
            try FileManager.default.removeItem(at: url)
            withAnimation(.easeOut(duration: 0.2)) {
                localFiles.removeAll { $0.path == url.path }
            }
            onToast("已删除 \(url.lastPathComponent)")
        } catch {
            onToast("删除失败: \(error.localizedDescription)")
        }
    }

    private func quickLocChip(_ title: String, _ key: String, icon: String) -> some View {
        let active = isActiveTargetMobile
            ? (resolvedPath == key || currentPath == key)
            : (currentPath.uppercased() == key)
        return Button {
            searchQuery = ""
            currentPath = key
            Task { await loadRemoteDir(key, clearExisting: true) }
        } label: {
            Label(title, systemImage: icon)
                .font(.caption.weight(.semibold))
                .foregroundStyle(active ? .white : textPrimary)
                .padding(.horizontal, 12)
                .padding(.vertical, 7)
                .background(active ? brandBlue : Color.white, in: Capsule())
        }
        .buttonStyle(.plain)
    }

    private func resolveSearchPath(_ raw: String) -> String? {
        if isActiveTargetMobile {
            let q = raw.trimmingCharacters(in: .whitespacesAndNewlines).replacingOccurrences(of: "\\", with: "/")
            guard !q.isEmpty else { return nil }
            if q == "/" { return "/" }
            if q.hasPrefix("/") { return q }
            if q.contains("/") {
                return joinRemotePath(base: resolvedPath.isEmpty ? "/" : resolvedPath, name: q, isMobile: true)
            }
            return nil
        }
        let q = raw.trimmingCharacters(in: .whitespacesAndNewlines).replacingOccurrences(of: "/", with: "\\")
        guard !q.isEmpty else { return nil }
        switch q.uppercased() {
        case "DESKTOP", "桌面": return "DESKTOP"
        case "DOWNLOADS", "下载": return "DOWNLOADS"
        case "DOCUMENTS", "文档": return "DOCUMENTS"
        case "DRIVES", "磁盘", "此电脑": return "DRIVES"
        default:
            let chars = Array(q)
            if chars.count == 2, chars[0].isLetter, chars[1] == ":" {
                return q.uppercased() + "\\"
            }
            if chars.count >= 3, chars[0].isLetter, chars[1] == ":", chars[2] == "\\" {
                return q
            }
            if q.contains("\\") {
                return joinWinPath(base: resolvedPath, name: q.trimmingCharacters(in: CharacterSet(charactersIn: "\\")))
            }
            return nil
        }
    }

    private func submitPathSearch() {
        let q = searchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty, !activeDeviceId.isEmpty else { return }
        if let direct = resolveSearchPath(q) {
            currentPath = direct
            searchQuery = ""
            Task { await loadRemoteDir(direct, clearExisting: true) }
            return
        }
        if let exactDir = entries.first(where: { $0.is_dir && $0.name.caseInsensitiveCompare(q) == .orderedSame }) {
            let next = joinRemotePath(base: resolvedPath, name: exactDir.name, isMobile: isActiveTargetMobile)
            currentPath = next
            searchQuery = ""
            Task { await loadRemoteDir(next, clearExisting: true) }
        }
    }

    private func segmentPill(_ title: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.footnote.weight(active ? .semibold : .medium))
                .foregroundStyle(active ? textPrimary : textSecondary)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 7)
                .background(active ? Color.white : Color.clear, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    @MainActor
    private func loadRemoteDir(_ path: String, clearExisting: Bool = false, overrideTargetId: String? = nil) async {
        let targetId = overrideTargetId ?? activeDeviceId
        let receipt = bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
        guard !targetId.isEmpty, bridge.isToolsRequestCurrent(receipt) else { return }
        loadSeq += 1
        let reqSeq = loadSeq
        if clearExisting {
            entries = []
        }
        hasListedDirectory = false
        loading = true
        loadingMore = false
        nextCursor = 0
        hasMorePages = false
        skippedCount = 0
        errorMsg = nil
        errorKind = ""
        permissionHint = nil
        let isMobile = isDeviceMobile(targetId)
        let reqPath = isMobile ? ((path == "DESKTOP" || path == "DRIVES" || path.isEmpty) ? "/" : path) : path
        let wsUrl = HubAccountClient.httpToWs(hubHttp)
        var p2pOk = false
        var p2pErrKind = "io_error"
        var p2pErrMsg: String? = nil
        do {
            let page = try await bridge.listRemoteDirPage(
                hubUrl: wsUrl,
                targetId: targetId,
                remotePath: reqPath,
                cursor: 0,
                limit: 500,
                query: "",
                forceRelay: false, receipt: receipt
            )
            guard loadSeq == reqSeq, activeDeviceId == targetId else {
                return
            }
            guard bridge.isToolsRequestCurrent(receipt) else { return }
            if page.error_kind == "permission_denied" || (page.error?.isEmpty == false && page.entries.isEmpty) {
                p2pErrKind = page.error_kind
                p2pErrMsg = friendlyErrorMessage(kind: page.error_kind, raw: page.error ?? "")
            } else {
                resolvedPath = page.path.isEmpty ? reqPath : page.path
                if isMobile {
                    currentPath = resolvedPath
                }
                entries = page.entries
                nextCursor = page.next_cursor
                hasMorePages = page.has_more
                skippedCount = page.skipped_count
                errorKind = page.error_kind
                hasListedDirectory = true
                p2pOk = true
            }
        } catch {
            guard loadSeq == reqSeq, activeDeviceId == targetId else {
                return
            }
            guard bridge.isToolsRequestCurrent(receipt) else { return }
            if error is CancellationError {
                loading = false
                return
            }
            p2pErrKind = "io_error"
            p2pErrMsg = error.localizedDescription
        }

        guard bridge.isToolsRequestCurrent(receipt) else { return }
        if !p2pOk {
            // For legacy mobile peers that have not yet enabled native P2P file_host, fall back
            // to lightweight metadata-only directory listing (file bodies still stay pure P2P).
            if p2pErrKind != "permission_denied" && isMobile && !authToken.isEmpty {
                do {
                    let listing = try await MobileFileAgent.listRemoteMobileDir(
                        hubHttp: hubHttp,
                        token: authToken,
                        targetDeviceId: targetId,
                        path: reqPath
                    )
                    guard loadSeq == reqSeq, activeDeviceId == targetId else { return }
                    guard bridge.isToolsRequestCurrent(receipt) else { return }
                    resolvedPath = listing.path
                    currentPath = listing.path
                    if listing.permissionNeeded {
                        entries = []
                        permissionHint = "对方手机尚未授予存储访问权限，请在对方手机上打开 Qlink 并授权文件访问"
                    } else {
                        entries = listing.entries
                        hasListedDirectory = true
                    }
                    p2pOk = true // Handled, including authoritative permission denial.
                } catch {
                    guard loadSeq == reqSeq, activeDeviceId == targetId else { return }
                    guard bridge.isToolsRequestCurrent(receipt) else { return }
                    if p2pErrMsg == nil { p2pErrMsg = error.localizedDescription }
                }
            }
            if !p2pOk, loadSeq == reqSeq, activeDeviceId == targetId {
                entries = []
                errorKind = p2pErrKind
                errorMsg = p2pErrMsg ?? "目录读取失败"
            }
        }
        if loadSeq == reqSeq {
            loading = false
        }
    }

    @MainActor
    private func loadNextRemotePage() async {
        let receipt = bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
        guard hasMorePages, !loading, !loadingMore, !activeDeviceId.isEmpty, bridge.isToolsRequestCurrent(receipt) else { return }
        let targetId = activeDeviceId
        let reqSeq = loadSeq
        let reqPath = resolvedPath.isEmpty ? currentPath : resolvedPath
        let cursor = nextCursor
        loadingMore = true
        do {
            let wsUrl = HubAccountClient.httpToWs(hubHttp)
            let page = try await bridge.listRemoteDirPage(
                hubUrl: wsUrl,
                targetId: targetId,
                remotePath: reqPath,
                cursor: cursor,
                limit: 500,
                query: "",
                forceRelay: false, receipt: receipt
            )
            guard loadSeq == reqSeq, activeDeviceId == targetId else {
                return
            }
            guard bridge.isToolsRequestCurrent(receipt) else { return }
            if page.error_kind == "permission_denied" || (page.error?.isEmpty == false && page.entries.isEmpty) {
                hasMorePages = false
                loadingMore = false
                guard bridge.isToolsRequestCurrent(receipt) else { return }
            if page.error_kind == "permission_denied" {
                    entries = []
                    hasListedDirectory = false
                    errorKind = page.error_kind
                    errorMsg = friendlyErrorMessage(kind: page.error_kind, raw: page.error ?? "")
                } else {
                    onToast(friendlyErrorMessage(kind: page.error_kind, raw: page.error ?? ""))
                }
                return
            }
            var seen = Set(entries.map(\.id))
            for item in page.entries where seen.insert(item.id).inserted {
                entries.append(item)
            }
            nextCursor = page.next_cursor
            hasMorePages = page.has_more
            skippedCount = max(skippedCount, page.skipped_count)
        } catch {
            guard loadSeq == reqSeq, activeDeviceId == targetId else { return }
            guard bridge.isToolsRequestCurrent(receipt) else { return }
            if error is CancellationError { loadingMore = false; return }
            hasMorePages = false
            onToast(error.localizedDescription)
        }
        if loadSeq == reqSeq {
            loadingMore = false
        }
    }

    private func friendlyErrorMessage(kind: String, raw: String) -> String {
        switch kind {
        case "permission_denied":
            return "无访问权限（需管理员或系统服务）"
        case "timeout":
            return "读取超时，点击重试"
        default:
            return raw
        }
    }

    @MainActor
    private func downloadEntry(_ entry: RemoteDirEntry) async {
        guard !activeDeviceId.isEmpty, bridge.isToolsRequestCurrent(viewToolsReceipt) else { return }
        let safeName = (entry.name as NSString).lastPathComponent
        let cleanName = safeName.isEmpty ? "download.bin" : safeName
        let finalTarget = downloadsDir.appendingPathComponent(cleanName)
        let remotePath = isActiveTargetMobile
            ? joinRemotePath(base: resolvedPath.isEmpty ? "/" : resolvedPath, name: entry.name, isMobile: true)
            : joinWinPath(base: resolvedPath, name: entry.name)
        // Resume only this peer, remote path and listed revision. Old ambiguous .name.qlinkpart
        // files are not deleted or silently appended to some other peer's same-named file.
        let identity = [activeDeviceId, remotePath, String(entry.size), String(entry.modified_unix_s)]
        guard let encoded = try? JSONEncoder().encode(identity) else { return }
        let key = SHA256.hash(data: encoded).map { String(format: "%02x", $0) }.joined()
        let partTarget = downloadsDir.appendingPathComponent(".\(key).qlinkpart")
        await runDownload(
            targetId: activeDeviceId,
            name: entry.name,
            remotePath: remotePath,
            partPath: partTarget.path,
            finalURL: finalTarget,
            expectedSize: entry.size
        )
    }

    private func runDownload(
        targetId: String,
        name: String,
        remotePath: String,
        partPath: String,
        finalURL: URL,
        expectedSize: UInt64
    ) async {
        let receipt = bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
        guard bridge.isToolsRequestCurrent(receipt) else { return }
        pausedTransfer = nil
        busyText = "正在下载 \(name)..."
        bridge.activeFileTransfer = FileTransferProgress(
            direction: "download",
            name: name,
            remotePath: remotePath,
            localPath: partPath,
            doneBytes: (try? FileManager.default.attributesOfItem(atPath: partPath)[.size] as? UInt64) ?? 0,
            totalBytes: expectedSize,
            speedBps: 0,
            resumedFrom: 0,
            state: "running"
        )
        do {
            let wsUrl = HubAccountClient.httpToWs(hubHttp)
            let rc = try await bridge.downloadRemoteFile(
                hubUrl: wsUrl,
                targetId: targetId,
                remotePath: remotePath,
                localPath: partPath,
                forceRelay: false, receipt: receipt
            )
            guard bridge.isToolsRequestCurrent(receipt) else { return }
            if rc == -2 {
                let doneNow = bridge.activeFileTransfer?.doneBytes
                    ?? ((try? FileManager.default.attributesOfItem(atPath: partPath)[.size] as? UInt64) ?? 0)
                let totNow = max(expectedSize, bridge.activeFileTransfer?.totalBytes ?? 0)
                pausedTransfer = PausedIOSTransfer(
                    direction: "download",
                    targetId: targetId,
                    name: name,
                    remotePath: remotePath,
                    localPath: partPath,
                    finalLocalURL: finalURL,
                    doneBytes: doneNow,
                    totalBytes: totNow,
                    deleteLocalOnSuccess: true
                )
                onToast("已暂停下载，已保留进度（可随时继续）")
            } else {
                let partURL = URL(fileURLWithPath: partPath)
                if FileManager.default.fileExists(atPath: finalURL.path) {
                    _ = try FileManager.default.replaceItemAt(finalURL, withItemAt: partURL)
                } else {
                    try FileManager.default.moveItem(at: partURL, to: finalURL)
                }
                bridge.activeFileTransfer = nil
                refreshLocalFiles()
                onToast("已下载 \(name)")
                shareURL = finalURL
            }
        } catch {
            guard bridge.isToolsRequestCurrent(receipt), !(error is CancellationError) else { return }
            let doneNow = (try? FileManager.default.attributesOfItem(atPath: partPath)[.size] as? UInt64) ?? 0
            if doneNow > 0 {
                pausedTransfer = PausedIOSTransfer(
                    direction: "download",
                    targetId: targetId,
                    name: name,
                    remotePath: remotePath,
                    localPath: partPath,
                    finalLocalURL: finalURL,
                    doneBytes: doneNow,
                    totalBytes: max(expectedSize, bridge.activeFileTransfer?.totalBytes ?? 0),
                    deleteLocalOnSuccess: true
                )
            }
            onToast("下载中断（已保留断点）: \(error.localizedDescription)")
        }
        busyText = nil
    }

    private func resumePausedTransfer(_ task: PausedIOSTransfer) async {
        guard activeDeviceId == task.targetId, bridge.isToolsRequestCurrent(viewToolsReceipt) else { return }
        if task.direction == "download", let finalURL = task.finalLocalURL {
            await runDownload(
                targetId: task.targetId,
                name: task.name,
                remotePath: task.remotePath,
                partPath: task.localPath,
                finalURL: finalURL,
                expectedSize: task.totalBytes
            )
        } else {
            await runUpload(
                targetId: task.targetId,
                name: task.name,
                localPath: task.localPath,
                remoteTarget: task.remotePath,
                expectedSize: task.totalBytes,
                deleteLocalOnSuccess: task.deleteLocalOnSuccess
            )
        }
    }

    private func uploadFile(_ pickedUrl: URL) async {
        guard !activeDeviceId.isEmpty, bridge.isToolsRequestCurrent(viewToolsReceipt) else { return }
        let granted = pickedUrl.startAccessingSecurityScopedResource()
        defer { if granted { pickedUrl.stopAccessingSecurityScopedResource() } }

        let name = pickedUrl.lastPathComponent
        let tmpCopy = FileManager.default.temporaryDirectory.appendingPathComponent("qlink_up_\(UUID().uuidString)_\(name)")
        try? FileManager.default.removeItem(at: tmpCopy)

        do {
            try FileManager.default.copyItem(at: pickedUrl, to: tmpCopy)
        } catch {
            onToast("读取本地文件失败: \(error.localizedDescription)")
            return
        }

        if isActiveTargetMobile {
            await runMobileUpload(localFileURL: tmpCopy, fileName: name, removeAfter: true)
            return
        }

        let fileSize = (try? FileManager.default.attributesOfItem(atPath: tmpCopy.path)[.size] as? UInt64) ?? 0
        let targetDir = (resolvedPath.isEmpty || resolvedPath == "DRIVES") ? "DESKTOP" : resolvedPath
        let remoteTarget = joinWinPath(base: targetDir, name: name)
        await runUpload(
            targetId: activeDeviceId,
            name: name,
            localPath: tmpCopy.path,
            remoteTarget: remoteTarget,
            expectedSize: fileSize
        )
    }

    @MainActor
    private func uploadLocalDocumentFile(_ localUrl: URL) async {
        guard !activeDeviceId.isEmpty, bridge.isToolsRequestCurrent(viewToolsReceipt) else { return }
        let name = localUrl.lastPathComponent
        if isActiveTargetMobile {
            await runMobileUpload(localFileURL: localUrl, fileName: name, removeAfter: false)
            return
        }
        let tmpCopy = FileManager.default.temporaryDirectory.appendingPathComponent("qlink_up_\(UUID().uuidString)_\(name)")
        try? FileManager.default.removeItem(at: tmpCopy)
        do {
            try FileManager.default.copyItem(at: localUrl, to: tmpCopy)
        } catch {
            onToast("读取本地文件失败: \(error.localizedDescription)")
            return
        }
        let fileSize = (try? FileManager.default.attributesOfItem(atPath: tmpCopy.path)[.size] as? UInt64) ?? 0
        let targetDir = (resolvedPath.isEmpty || resolvedPath == "DRIVES") ? "DESKTOP" : resolvedPath
        let remoteTarget = joinWinPath(base: targetDir, name: name)
        await runUpload(
            targetId: activeDeviceId,
            name: name,
            localPath: tmpCopy.path,
            remoteTarget: remoteTarget,
            expectedSize: fileSize
        )
    }

    @MainActor
    private func runMobileUpload(localFileURL: URL, fileName: String, removeAfter: Bool) async {
        guard bridge.isToolsRequestCurrent(viewToolsReceipt) else { return }
        let targetDir = resolvedPath.isEmpty ? "/" : resolvedPath
        let remoteTarget = joinRemotePath(base: targetDir, name: fileName, isMobile: true)
        let fileSize = (try? FileManager.default.attributesOfItem(atPath: localFileURL.path)[.size] as? UInt64) ?? 0
        await runUpload(
            targetId: activeDeviceId,
            name: fileName,
            localPath: localFileURL.path,
            remoteTarget: remoteTarget,
            expectedSize: fileSize,
            deleteLocalOnSuccess: removeAfter
        )
    }

    @MainActor
    private func createRemoteMobileFolder(_ rawName: String) async {
        guard !activeDeviceId.isEmpty, isActiveTargetMobile, bridge.isToolsRequestCurrent(viewToolsReceipt) else { return }
        guard !authToken.isEmpty else {
            onToast("未登录，无法创建文件夹")
            return
        }
        let trimmed = rawName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !trimmed.contains("/"), !trimmed.contains("\\"), trimmed != ".", trimmed != ".." else {
            onToast("文件夹名称无效")
            return
        }
        let targetDir = resolvedPath.isEmpty ? "/" : resolvedPath
        let owner = actionOwner
        let newPath = joinRemotePath(base: targetDir, name: trimmed, isMobile: true)
        busyText = "正在创建文件夹..."
        do {
            try await MobileFileAgent.mkdirRemoteMobile(
                hubHttp: hubHttp,
                token: authToken,
                targetDeviceId: activeDeviceId,
                path: newPath
            )
            guard bridge.isToolsRequestCurrent(viewToolsReceipt) else { return }
            onToast("已创建文件夹 \(trimmed)")
            if actionOwner == owner { await loadRemoteDir(targetDir) }
        } catch {
            onToast("创建失败: \(error.localizedDescription)")
        }
        busyText = nil
    }

    @MainActor
    private func deleteRemoteMobileEntry(_ entry: RemoteDirEntry) async {
        guard !activeDeviceId.isEmpty, isActiveTargetMobile, bridge.isToolsRequestCurrent(viewToolsReceipt) else { return }
        guard !authToken.isEmpty else {
            onToast("未登录，无法删除")
            return
        }
        let targetDir = resolvedPath.isEmpty ? "/" : resolvedPath
        let owner = actionOwner
        let targetPath = joinRemotePath(base: targetDir, name: entry.name, isMobile: true)
        busyText = "正在删除 \(entry.name)..."
        do {
            try await MobileFileAgent.deleteRemoteMobileFile(
                hubHttp: hubHttp,
                token: authToken,
                targetDeviceId: activeDeviceId,
                path: targetPath
            )
            guard bridge.isToolsRequestCurrent(viewToolsReceipt) else { return }
            onToast("已删除 \(entry.name)")
            if actionOwner == owner { await loadRemoteDir(targetDir) }
        } catch {
            onToast("删除失败: \(error.localizedDescription)")
        }
        busyText = nil
    }

    private func runUpload(
        targetId: String,
        name: String,
        localPath: String,
        remoteTarget: String,
        expectedSize: UInt64,
        deleteLocalOnSuccess: Bool = true
    ) async {
        let receipt = bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
        guard bridge.isToolsRequestCurrent(receipt) else { return }
        pausedTransfer = nil
        busyText = "正在上传 \(name)..."
        bridge.activeFileTransfer = FileTransferProgress(
            direction: "upload",
            name: name,
            remotePath: remoteTarget,
            localPath: localPath,
            doneBytes: 0,
            totalBytes: expectedSize,
            speedBps: 0,
            resumedFrom: 0,
            state: "running"
        )
        do {
            let wsUrl = HubAccountClient.httpToWs(hubHttp)
            let rc = try await bridge.uploadLocalFile(
                hubUrl: wsUrl,
                targetId: targetId,
                localPath: localPath,
                remotePath: remoteTarget,
                forceRelay: false, receipt: receipt
            )
            guard bridge.isToolsRequestCurrent(receipt) else { return }
            if rc == -2 {
                pausedTransfer = PausedIOSTransfer(
                    direction: "upload",
                    targetId: targetId,
                    name: name,
                    remotePath: remoteTarget,
                    localPath: localPath,
                    finalLocalURL: nil,
                    doneBytes: bridge.activeFileTransfer?.doneBytes ?? 0,
                    totalBytes: max(expectedSize, bridge.activeFileTransfer?.totalBytes ?? 0),
                    deleteLocalOnSuccess: deleteLocalOnSuccess
                )
                onToast("已暂停上传，点击继续可断点续传")
            } else {
                if deleteLocalOnSuccess && rc >= 0 {
                    try? FileManager.default.removeItem(atPath: localPath)
                }
                bridge.activeFileTransfer = nil
                onToast("已上传 \(name)")
                if targetId == activeDeviceId { await loadRemoteDir(currentPath) }
            }
        } catch {
            guard bridge.isToolsRequestCurrent(receipt), !(error is CancellationError) else { return }
            pausedTransfer = PausedIOSTransfer(
                direction: "upload",
                targetId: targetId,
                name: name,
                remotePath: remoteTarget,
                localPath: localPath,
                finalLocalURL: nil,
                doneBytes: bridge.activeFileTransfer?.doneBytes ?? 0,
                totalBytes: max(expectedSize, bridge.activeFileTransfer?.totalBytes ?? 0),
                deleteLocalOnSuccess: deleteLocalOnSuccess
            )
            onToast("上传中断（可继续续传）: \(error.localizedDescription)")
        }
        busyText = nil
    }

    private func navigateUp() {
        if isActiveTargetMobile {
            let trimmed = resolvedPath.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            guard !trimmed.isEmpty else {
                currentPath = "/"
                Task { await loadRemoteDir("/", clearExisting: true) }
                return
            }
            if let idx = trimmed.lastIndex(of: "/") {
                let parent = "/" + String(trimmed[..<idx])
                currentPath = parent
                Task { await loadRemoteDir(parent, clearExisting: true) }
            } else {
                currentPath = "/"
                Task { await loadRemoteDir("/", clearExisting: true) }
            }
            return
        }
        let p = resolvedPath.trimmingCharacters(in: CharacterSet(charactersIn: "\\/"))
        if p.count <= 2 && p.hasSuffix(":") {
            currentPath = "DRIVES"
            Task { await loadRemoteDir("DRIVES", clearExisting: true) }
            return
        }
        if let idx = p.lastIndex(of: "\\") {
            let parent = String(p[..<idx])
            let next = parent.hasSuffix(":") ? parent + "\\" : parent
            currentPath = next
            Task { await loadRemoteDir(next, clearExisting: true) }
        } else {
            currentPath = "DRIVES"
            Task { await loadRemoteDir("DRIVES", clearExisting: true) }
        }
    }

    private func joinRemotePath(base: String, name: String, isMobile: Bool) -> String {
        if isMobile {
            let cleanName = name.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            let trimmedBase = base.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmedBase.isEmpty || trimmedBase == "/" {
                return "/" + cleanName
            }
            let b = trimmedBase.hasSuffix("/") ? String(trimmedBase.dropLast()) : trimmedBase
            return b + "/" + cleanName
        }
        return joinWinPath(base: base, name: name)
    }

    private func joinWinPath(base: String, name: String) -> String {
        if base == "DRIVES" || base.isEmpty { return name }
        if base.hasSuffix("\\") || base.hasSuffix("/") { return base + name }
        return base + "\\" + name
    }

    private func refreshLocalFiles() {
        let urls = (try? FileManager.default.contentsOfDirectory(
            at: downloadsDir,
            includingPropertiesForKeys: [.contentModificationDateKey, .fileSizeKey],
            options: [.skipsHiddenFiles]
        )) ?? []
        localFiles = urls.sorted { $0.lastPathComponent < $1.lastPathComponent }
    }

    private func iconForFile(_ name: String) -> String {
        let ext = (name as NSString).pathExtension.lowercased()
        switch ext {
        case "png", "jpg", "jpeg", "webp", "gif", "heic": return "photo"
        case "mp4", "mov", "mkv", "avi": return "film"
        case "mp3", "wav", "flac", "aac": return "music.note"
        case "zip", "rar", "7z", "tar", "gz": return "archivebox"
        case "pdf": return "doc.richtext"
        case "exe", "msi", "apk", "ipa": return "shippingbox"
        default: return "doc"
        }
    }

    private func formatBytes(_ bytes: UInt64) -> String {
        RemoteSessionStore.formatTrafficBytes(bytes)
    }
}

private struct IdentifiableURL: Identifiable {
    let url: URL
    var id: String { url.path }
}

private struct IOSShareSheet: UIViewControllerRepresentable {
    let items: [Any]
    func makeUIViewController(context: Context) -> UIActivityViewController {
        UIActivityViewController(activityItems: items, applicationActivities: nil)
    }
    func updateUIViewController(_ uiViewController: UIActivityViewController, context: Context) {}
}
